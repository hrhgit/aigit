import AigitFormal.WarmCost

/-!
The unit is one stage chosen by the build tool (for example a library, a build
script or a link). The file-system guarantee, the lifetime of the shared copy
and the cost of obtaining a result are independent assumptions.
-/
namespace WarmReuse

/-- Identity includes the file, not just its pathname. Zero denotes no evidence. -/
structure Stamp where
  file : Nat
  generation : Nat
  deriving DecidableEq

def unchanged (a b : Stamp) : Bool := decide (a = b ∧ a.generation ≠ 0)

/-- One implication is all the file system promises. Different stamps may still
    describe the same bytes. An observation policy sees the stamps alone. -/
def Consistent (a b : Stamp) (before after : Nat) : Prop :=
  a = b → a.generation ≠ 0 → before = after

def Safe (skip : Stamp → Stamp → Bool) : Prop :=
  ∀ a b before after, Consistent a b before after → skip a b = true → before = after

theorem safe : Safe unchanged := by
  intro a b x y evidence hit
  obtain ⟨same, known⟩ := of_decide_eq_true hit
  exact evidence same known

/-- The clone sees the source between publication and a final observation.
    Assume a fixed file and a nondecreasing count of data modifications.
    A missing observation is zero. The middle count need not be observed. -/
theorem snapshot {first mid last : Stamp} {published copied : Nat}
    (sameFile : first.file = mid.file)
    (before : first.generation ≤ mid.generation) (after : mid.generation ≤ last.generation)
    (consistent : Consistent first mid published copied) (hit : unchanged first last = true) :
    published = copied := by
  obtain ⟨rfl, known⟩ := of_decide_eq_true hit
  apply consistent _ known
  cases first
  cases mid
  simp only [Stamp.mk.injEq]
  exact ⟨sameFile, Nat.le_antisymm before after⟩

/-- The cache publishes fresh files by renaming a complete directory. Replacing
    a file during the observation interval must change its identity at the
    end (no swap back). Ordinary copies require a content check. -/
inductive Verified (published copied : Nat) : Prop where
  | read (checked : published = copied)
  | clone (a b c : Stamp) (evidence : Consistent a b published copied)
      (stable : a.file = c.file → a.file = b.file ∧
        a.generation ≤ b.generation ∧ b.generation ≤ c.generation)
      (hit : unchanged a c = true)

/-- Each reader chooses one complete record, then checks all outputs against
    it, even if another reader finishes a repair between two file copies. -/
theorem read_bundle {ι : Type} {record privateCopy : ι → Nat}
    (checks : ∀ i, Verified (record i) (privateCopy i)) : record = privateCopy := by
  funext i
  cases checks i with
  | read equal => exact equal
  | clone a b c evidence stable hit =>
    obtain ⟨same, _⟩ := of_decide_eq_true hit
    obtain ⟨file, before, after⟩ := stable (congrArg Stamp.file same)
    exact snapshot file before after evidence hit

/-- Re-reading a valid record for each individual file can mix a program
    with an older symbol file. Both valid releases have matching IDs. -/
theorem split_record_unsafe :
    ∃ a b : Nat × Nat, a.1 = a.2 ∧ b.1 = b.2 ∧
      Verified a.1 a.1 ∧ Verified b.2 b.2 ∧ a.1 ≠ b.2 := by
  exact ⟨(0, 0), (1, 1), rfl, rfl, .read rfl, .read rfl, by decide⟩

/-- If one only knows that the two endpoint byte strings agree, a snapshot
    between them may still have seen different bytes. -/
theorem endpoints_insufficient :
    ¬ (∀ (a b c : Stamp) (x y z : Nat), Consistent a b x y → Consistent b c y z →
        Consistent a c x z → unchanged a c = true → x = y) := by
  intro rule
  have bad := rule ⟨1, 1⟩ ⟨1, 2⟩ ⟨1, 1⟩ 0 1 0
  exact Nat.zero_ne_one (bad (by simp [Consistent]) (by simp [Consistent])
    (by simp [Consistent]) (by decide))

/-- On any other pair of observations both identical and different bytes
    are possible. Thus every universally safe shortcut is contained in this one. -/
theorem maximal {skip : Stamp → Stamp → Bool} (h : Safe skip) (a b : Stamp)
    (hit : skip a b = true) : unchanged a b = true := by
  apply decide_eq_true
  apply Classical.byContradiction
  intro missing
  have different : Consistent a b 0 1 := fun eq nz => False.elim (missing ⟨eq, nz⟩)
  exact Nat.zero_ne_one (h a b 0 1 different hit)

theorem must_read {skip : Stamp → Stamp → Bool} (h : Safe skip) (a b : Stamp)
    (missing : a.file ≠ b.file ∨ a.generation = 0 ∨ a.generation ≠ b.generation) :
    skip a b = false := by
  cases hit : skip a b with
  | false => rfl
  | true =>
    obtain ⟨rfl, nz⟩ := of_decide_eq_true (maximal h a b hit)
    simp [nz] at missing

/-- An edit can keep both length and modification time. Even one-byte
    files with identical observations need not have identical contents. -/
theorem preserved_time (skip : Nat × Nat → Nat × Nat → Bool)
    (h : ∀ (x y : List UInt8) (t u : Nat), skip (x.length, t) (y.length, u) = true → x = y)
    (t : Nat) : skip (1, t) (1, t) = false := by
  cases hit : skip (1, t) (1, t) with
  | false => rfl
  | true => exact absurd (h [0] [1] t t hit) (by decide)

/-- A single lookup before waiting works for every deterministic compiler
    precisely when its key still describes the requested inputs afterwards. -/
theorem check_once_iff (before after : WarmCost.Key) :
    (∀ compile : WarmCost.Key → Nat, compile before = compile after) ↔ before = after := by
  constructor
  · intro all
    have eq := all (fun k => if k = before then 0 else 1)
    by_cases same : after = before
    · exact same.symm
    · simp [same] at eq
  · intro same compile
    rw [same]

structure Check where
  previous : Stamp
  current : Stamp
  bytes : Nat

def reads (skip : Stamp → Stamp → Bool) (checks : List Check) : Nat :=
  (checks.map fun c => if skip c.previous c.current then 0 else c.bytes).sum

theorem least_reads {skip : Stamp → Stamp → Bool} (h : Safe skip) (checks : List Check) :
    reads unchanged checks ≤ reads skip checks := by
  induction checks with
  | nil => exact Nat.le_refl _
  | cons c cs ih =>
    unfold reads at *
    simp only [List.map_cons, List.sum_cons]
    apply Nat.add_le_add _ ih
    by_cases hit : skip c.previous c.current = true
    · simp [hit, maximal h _ _ hit]
    · simp [hit]; split <;> simp

/-- A temporary output may disappear after the last client. Each user joins
    before waiting. Successful uses are ordered at the lock for that key. -/
inductive Event where
  | join
  | use

def busy : Nat → List Event → Prop
  | n, [] => n = 0
  | n, .join :: es => busy (n + 1) es
  | n, .use :: es => 0 < n ∧ (n = 1 → es = []) ∧ busy (n - 1) es

def builds : Nat → Bool → List Event → Nat
  | _, _, [] => 0
  | n, ready, .join :: es => builds (n + 1) ready es
  | n, ready, .use :: es => (if ready then 0 else 1) + builds (n - 1) (decide (1 < n)) es

/-- During one uninterrupted group we have the same build count as permanent
    publication, including arrivals after the first successful use. -/
theorem one_group (events : List Event) (n : Nat) (ready : Bool)
    (full : busy n events) (work : 0 < n ∨ events ≠ []) :
    builds n ready events = if ready then 0 else 1 := by
  induction events generalizing n ready with
  | nil => simp [busy] at full; simp [full] at work
  | cons e es ih =>
    cases e with
    | join => exact ih (n + 1) ready full (Or.inl (Nat.succ_pos _))
    | use =>
      obtain ⟨pos, last, rest⟩ := full
      by_cases one : n = 1
      · simp [builds, last one]
      · have many : 1 < n := by omega
        have tail := ih (n - 1) true rest (Or.inl (by omega))
        simp [builds, many, tail]

theorem later_miss : builds 0 false [.join, .use, .join, .use] = 2 := by decide

/-- A batch pays for the coordinator and, once, for building the client.
    Both hits and actual builds can be served. Each fallback (such as a busy
    key) also starts an ordinary worker. Compiler work is common to both. -/
theorem batch_break_even (served fallback setup start client common : Nat) :
    setup + start + (served + fallback) * client + fallback * start + common ≤
        (served + fallback) * start + common ↔
    setup + start + (served + fallback) * client ≤ served * start := by
  rw [Nat.add_mul served fallback start]
  omega

/-- Readers of a published result need only their own checks. With a common
    start, enough processors and fixed durations, the slowest reader is the
    earliest possible finish for all readers. Include contention in durations. -/
def finish : List Nat → Nat
  | [] => 0
  | t :: rest => max t (finish rest)

theorem parallel_least (times : List Nat) (deadline : Nat) :
    finish times ≤ deadline ↔ ∀ t ∈ times, t ≤ deadline := by
  induction times with
  | nil => simp [finish]
  | cons t ts ih =>
    simp only [finish, List.forall_mem_cons, ← ih]
    omega

/-- In particular, two independent readers (including symbol extraction
    and stripping) can spend at most the shorter step on extra coordination. -/
theorem overlap_break_even (a b extra : Nat) :
    finish [a, b] + extra ≤ a + b ↔ extra ≤ min a b := by
  simp only [finish]
  omega

/-! One compilation can have a smaller, complete downstream key. For example
    the ordered object and library contents, options and toolchain determine
    a native link. Assume both stages publish every success, with no eviction.
    The projection must preserve everything the downstream tool observes. -/
open WarmCost (Key)

def work (weight : Key → Nat) (ready : List Key) : List Key → Nat
  | [] => 0
  | k :: ks => (if k ∈ ready then 0 else weight k) + work weight (k :: ready) ks

/-- Only new upstream keys whose downstream inputs were seen before count
    as additional savings. A hit on the entire compilation saves nothing twice. -/
def avoided (stage : Key → Key) (weight : Key → Nat) (ready : List Key) : List Key → Nat
  | [] => 0
  | k :: ks => (if k ∉ ready ∧ stage k ∈ ready.map stage then weight (stage k) else 0) +
               avoided stage weight (k :: ready) ks

theorem stage_work (stage : Key → Key) (weight : Key → Nat) (ready jobs : List Key) :
    work (weight ∘ stage) ready jobs =
      work weight (ready.map stage) (jobs.map stage) + avoided stage weight ready jobs := by
  induction jobs generalizing ready with
  | nil => rfl
  | cons k ks ih =>
    simp only [List.map_cons, work, avoided, Function.comp_apply]
    rw [ih (k :: ready), List.map_cons]
    by_cases seen : k ∈ ready
    · have hit : stage k ∈ ready.map stage := List.mem_map_of_mem seen
      simp only [seen, hit, ite_true, not_true, false_and, ite_false]
      omega
    · by_cases hit : stage k ∈ ready.map stage <;>
        simp only [seen, hit, ite_true, ite_false, not_false_eq_true, and_self, and_false] <;>
        omega

theorem stage_break_even (stage : Key → Key) (weight : Key → Nat) (ready jobs : List Key)
    (extra : Nat) :
    work weight (ready.map stage) (jobs.map stage) + extra ≤ work (weight ∘ stage) ready jobs ↔
      extra ≤ avoided stage weight ready jobs := by
  rw [stage_work]
  omega

/-! One complete payload per downstream key, with references from any number
    of input revisions. Count logical payload bytes, excluding the index and
    physical sharing of blocks between distinct payloads. -/
def keepNew (ready : List Key) : List Key → List Key
  | [] => []
  | k :: ks => if k ∈ ready then keepNew ready ks else k :: keepNew (k :: ready) ks

def Covers (ready stored jobs : List Key) : Prop :=
  ∀ k ∈ jobs, k ∈ ready ∨ k ∈ stored

theorem kept_covers (ready jobs : List Key) : Covers ready (keepNew ready jobs) jobs := by
  induction jobs generalizing ready with
  | nil => simp [Covers]
  | cons k ks ih =>
    intro item member
    rw [keepNew]
    split
    · next seen =>
        rcases List.mem_cons.mp member with rfl | tail
        · exact Or.inl seen
        · exact ih ready item tail
    · rcases List.mem_cons.mp member with rfl | tail
      · simp
      · have cover := ih (k :: ready) item tail
        simp only [List.mem_cons] at cover ⊢
        exact cover.elim (fun h => h.elim (fun eq => .inr (.inl eq)) Or.inl)
          (fun h => .inr (.inr h))

private theorem redundant (w : Key → Nat) (ready jobs : List Key) (k : Key) (h : k ∈ ready) :
    work w (k :: ready) jobs = work w ready jobs := by
  suffices ∀ (xs ys : List Key), (∀ i, i ∈ xs ↔ i ∈ ys) → work w xs jobs = work w ys jobs by
    apply this
    intro i
    simp only [List.mem_cons]
    exact ⟨fun hi => hi.elim (fun eq => eq.symm ▸ h) id, Or.inr⟩
  induction jobs with
  | nil => intros; rfl
  | cons j js ih =>
    intro xs ys same
    rw [work, work, ih (j :: xs) (j :: ys) (by simp [same])]
    simp only [same j]

theorem kept_cost (w : Key → Nat) (ready jobs : List Key) :
    ((keepNew ready jobs).map w).sum = work w ready jobs := by
  induction jobs generalizing ready with
  | nil => rfl
  | cons k ks ih =>
    by_cases seen : k ∈ ready
    · simp [keepNew, work, seen, ih, redundant w ready ks k seen]
    · simp [keepNew, work, seen, ih]

private theorem remove_one (w : Key → Nat) (k : Key) (xs : List Key) (h : k ∈ xs) :
    (xs.map w).sum = w k + ((xs.erase k).map w).sum := by
  induction xs with
  | nil => simp at h
  | cons x xs ih =>
    by_cases eq : x = k
    · subst x; simp
    · have tail := ih (by simpa [Ne.symm eq] using h)
      rw [List.erase_cons_tail (by simpa using eq)]
      simp only [List.map_cons, List.sum_cons]
      omega

theorem kept_least (w : Key → Nat) (ready stored jobs : List Key) (all : Covers ready stored jobs) :
    work w ready jobs ≤ (stored.map w).sum := by
  induction jobs generalizing ready stored with
  | nil => simp [work]
  | cons k ks ih =>
    rw [work]
    by_cases seen : k ∈ ready
    · rw [ite_eq_left seen, Nat.zero_add, redundant w ready ks k seen]
      exact ih ready stored (fun i hi => all i (by simp [hi]))
    · have saved := (all k (by simp)).resolve_left seen
      rw [ite_eq_right seen, remove_one w k stored saved]
      apply Nat.add_le_add_left
      apply ih
      intro i hi
      by_cases eq : i = k
      · simp [eq]
      · simpa [eq] using all i (by simp [hi])

/-! Independent blocks in a private clone. A write replaces one whole block.
    The last block can be shorter. The bytes, not a compiler ID, decide. -/
abbrev Block := List UInt8

inductive Patch : List Block → List Block → Nat → Prop where
  | done : Patch [] [] 0
  | keep : Patch xs ys n → Patch (x :: xs) (x :: ys) n
  | write : Patch xs ys n → Patch (x :: xs) (y :: ys) (n + 1)

def differences : List Block → List Block → Nat
  | x :: xs, y :: ys => differences xs ys + if x = y then 0 else 1
  | _, _ => 0

theorem patch_exact {xs ys : List Block} (size : xs.length = ys.length) :
    Patch xs ys (differences xs ys) := by
  induction xs generalizing ys with
  | nil => cases ys <;> simp_all [differences, Patch.done]
  | cons x xs ih =>
    cases ys with
    | nil => simp at size
    | cons y ys =>
      have tail := ih (Nat.succ.inj size)
      rw [differences]
      by_cases eq : x = y
      · subst y; simpa using Patch.keep (x := x) tail
      · rw [ite_eq_right eq]; exact .write tail

theorem patch_least {xs ys : List Block} {n : Nat} (p : Patch xs ys n) :
    differences xs ys ≤ n := by
  induction p with
  | done => exact Nat.le_refl _
  | keep _ ih => simpa [differences] using ih
  | write _ ih => rw [differences]; split <;> omega

/-- Resize the private clone before comparing it. Blocks have a common width
    except possibly the last. A shorter file loses its tail, an extension reads
    as zeroes. The cost of resizing is separate from the block writes. -/
def resize : List Block → List Block → List Block
  | _, [] => []
  | [], y :: ys => List.replicate y.length 0 :: resize [] ys
  | x :: xs, y :: ys => (x.take y.length ++ List.replicate (y.length - x.length) 0) :: resize xs ys

theorem resize_layout (xs ys : List Block) : (resize xs ys).map List.length = ys.map List.length := by
  induction ys generalizing xs with
  | nil => simp [resize]
  | cons y ys ih =>
    cases xs <;> simp [resize, ih]
    omega

theorem resized_optimal (xs ys : List Block) :
    ∃ cost, Patch (resize xs ys) ys cost ∧ ∀ n, Patch (resize xs ys) ys n → cost ≤ n := by
  have size := congrArg List.length (resize_layout xs ys)
  exact ⟨_, patch_exact (by simpa using size), fun _ p => patch_least p⟩

/-- For one stable key, requests in service order may have different costs.
    A client can build locally, build and publish, or take a published copy.
    Charge the verification and delivery work to the chosen branch. -/
structure Need where
  build : Nat
  publish : Nat
  fetch : Nat

inductive Feasible : Bool → List Need → Nat → Prop where
  | empty : Feasible ready [] 0
  | localBuild : Feasible ready tail cost → Feasible ready (d :: tail) (d.build + cost)
  | save : Feasible true tail cost → Feasible false (d :: tail) (d.build + d.publish + cost)
  | fetch : Feasible true tail cost → Feasible true (d :: tail) (d.fetch + cost)

def best : Bool → List Need → Nat
  | _, [] => 0
  | true, d :: tail => min d.build d.fetch + best true tail
  | false, d :: tail => d.build + min (best false tail) (d.publish + best true tail)

theorem attainable (ready : Bool) (ds : List Need) : Feasible ready ds (best ready ds) := by
  induction ds generalizing ready with
  | nil => exact .empty
  | cons d tail ih =>
    cases ready with
    | true =>
      rw [best, Nat.min_def]
      split
      · exact .localBuild (ih true)
      · exact .fetch (ih true)
    | false =>
      rw [best, Nat.min_def]
      split
      · exact .localBuild (ih false)
      · rw [← Nat.add_assoc]
        exact .save (ih true)

theorem least_cost {ready : Bool} {ds : List Need} {cost : Nat} (p : Feasible ready ds cost) :
    best ready ds ≤ cost := by
  induction p with
  | empty => simp [best]
  | @localBuild r _ _ _ _ ih => cases r <;> rw [best] <;> omega
  | save _ ih => rw [best]; omega
  | fetch _ ih => rw [best]; omega

theorem ready_no_worse (ds : List Need) : best true ds ≤ best false ds := by
  induction ds with
  | nil => exact Nat.le_refl _
  | cons d ds ih => simp only [best]; omega

/-- Our immediate publication policy need not know future requests. If taking
    a copy always costs at most rebuilding, its excess over an optimal plan is
    exactly the first publication cost less the remaining value of the copy,
    truncated at zero. In particular it can lose at most one publication. -/
theorem eager_gap (first : Need) (tail : List Need)
    (cheap : ∀ d ∈ tail, d.fetch ≤ d.build) :
    first.build + first.publish + (tail.map Need.fetch).sum =
      best false (first :: tail) + (first.publish - (best false tail - best true tail)) := by
  have use : (tail.map Need.fetch).sum = best true tail := by
    induction tail with
    | nil => rfl
    | cons d ds ih =>
      have fit := cheap d (by simp)
      have rest := ih (fun item h => cheap item (List.mem_cons_of_mem _ h))
      rw [List.map_cons, List.sum_cons, best, rest, Nat.min_eq_right fit]
  have := ready_no_worse tail
  rw [use]
  simp only [best]
  omega

/-- One known follower can justify publication without forecasting the rest
    of the queue. Later requests are free to select their cheaper alternative. -/
theorem follower_pays (first next : Need) (tail : List Need)
    (covers : first.publish + next.fetch ≤ next.build) :
    best false (first :: next :: tail) =
      first.build + first.publish + best true (next :: tail) := by
  have := ready_no_worse tail
  simp only [best]
  omega

/-- Even with a fixed, known cost per stage the first decision depends on future
    demand. Minimum compile count alone cannot prescribe a CPU-optimal policy. -/
theorem publication_tradeoff :
    let d : Need := ⟨10, 2, 1⟩
    best false [d] < d.build + d.publish ∧
    best false [d, d] < d.build + best false [d] := by decide

/-! Independent keys, arbitrary interleaving. In particular, a link in a
    new location can have a different key from its portable object code. -/
structure Job where
  id : Key
  need : Need

abbrev State := Key → Bool

def afterSave (s : State) (k : Key) : State := fun i => if i = k then true else s i

def requests (k : Key) : List Job → List Need
  | [] => []
  | j :: js => if j.id = k then j.need :: requests k js else requests k js

def total (s : State) (ks : List Key) (js : List Job) :=
  (ks.map fun k => best (s k) (requests k js)).sum

private theorem total_empty (s : State) (ks : List Key) : total s ks [] = 0 := by
  induction ks with
  | nil => rfl
  | cons k ks ih =>
    change best (s k) [] + total s ks [] = 0
    simp [best, ih]

inductive Plan : State → List Job → Nat → Prop where
  | empty : Plan s [] 0
  | localBuild : Plan s js cost → Plan s (j :: js) (j.need.build + cost)
  | save : s j.id = false → Plan (afterSave s j.id) js cost →
      Plan s (j :: js) (j.need.build + j.need.publish + cost)
  | fetch : s j.id = true → Plan s js cost → Plan s (j :: js) (j.need.fetch + cost)

private theorem rest (s : State) (k : Key) (ks : List Key) (js : List Job) (absent : k ∉ ks) :
    total (afterSave s k) ks js = total s ks js := by
  unfold total
  apply congrArg List.sum
  apply List.map_congr_left
  intro i member
  have different : i ≠ k := by rintro rfl; exact absent member
  simp [afterSave, different]

private theorem step (s : State) (ks : List Key) (j : Job) (js : List Job)
    (once : ks.Nodup) (member : j.id ∈ ks) :
    total s ks (j :: js) = if s j.id then
      min j.need.build j.need.fetch + total s ks js
    else min (j.need.build + total s ks js)
      (j.need.build + j.need.publish + total (afterSave s j.id) ks js) := by
  induction ks with
  | nil => simp at member
  | cons k ks ih =>
    obtain ⟨absent, distinct⟩ := List.nodup_cons.mp once
    have cons (t : State) (xs : List Job) :
        total t (k :: ks) xs = best (t k) (requests k xs) + total t ks xs := by
      simp [total]
    rw [cons, cons, cons, requests]
    by_cases same : j.id = k
    · subst k
      rw [rest _ _ _ _ absent]
      have tail : total s ks (j :: js) = total s ks js := by
        unfold total
        apply congrArg List.sum
        apply List.map_congr_left
        intro i hi
        have diff : j.id ≠ i := by rintro rfl; exact absent hi
        simp [requests, diff]
      rw [tail]
      cases s j.id <;> simp [afterSave, best] <;> omega
    · have h := ih distinct ((List.mem_cons.mp member).resolve_left same)
      rw [ite_eq_right same, h]
      have other : afterSave s j.id k = s k := by simp [afterSave, Ne.symm same]
      rw [other]
      split <;> omega

/-- The sum of the single-key optima is attainable in the original service
    order. No reordering, even between languages, is needed. -/
theorem mixed_attainable (s : State) (ks : List Key) (js : List Job) (once : ks.Nodup)
    (covers : ∀ j ∈ js, j.id ∈ ks) : Plan s js (total s ks js) := by
  induction js generalizing s with
  | nil =>
    rw [total_empty]
    exact .empty
  | cons j js ih =>
    have tail := fun t => ih t (fun i hi => covers i (List.mem_cons_of_mem _ hi))
    rw [step s ks j js once (covers j (by simp))]
    cases h : s j.id with
    | true =>
      simp only [↓reduceIte, Nat.min_def]
      split
      · exact .localBuild (tail s)
      · exact .fetch h (tail s)
    | false =>
      simp only [Bool.false_eq_true, ↓reduceIte, Nat.min_def]
      split
      · exact .localBuild (tail s)
      · exact .save h (tail _)

theorem mixed_least (ks : List Key) (once : ks.Nodup) {s : State} {js : List Job} {cost : Nat}
    (p : Plan s js cost) (covers : ∀ j ∈ js, j.id ∈ ks) : total s ks js ≤ cost := by
  induction p with
  | empty => simp [total_empty]
  | localBuild _ ih =>
    have tail := ih (fun i hi => covers i (List.mem_cons_of_mem _ hi))
    rw [step _ _ _ _ once (covers _ (by simp))]
    split <;> omega
  | save h _ ih =>
    have tail := ih (fun i hi => covers i (List.mem_cons_of_mem _ hi))
    rw [step _ _ _ _ once (covers _ (by simp)), h]
    simp only [Bool.false_eq_true, ↓reduceIte]
    omega
  | fetch h _ ih =>
    have tail := ih (fun i hi => covers i (List.mem_cons_of_mem _ hi))
    rw [step _ _ _ _ once (covers _ (by simp)), h, ite_eq_left rfl]
    omega

end WarmReuse
