import AigitFormal.Cleanup.Space
import AigitFormal.WarmReuse

/-!
An offline reference for small traces. At each checkpoint the batch has
completed and the cleaner chooses what to retain. A first empty batch models
pressure before the first build. No prefetch or eviction inside a batch.
The adapter supplies the actual dependency requests for each starting set,
including any dependencies avoided by hitting a finished product.
-/
namespace Cleanup.Offline
open WarmCost (Key)

structure Round where
  requests : List Key → List Key
  cpu : Key → Nat
  project : Project Key
  limit : Nat
  pinned : List Key := []

def Round.pool (r : Round) (ready : List Key) : List Key :=
  ready ++ WarmReuse.keepNew ready (r.requests ready)

/-- Additional restrictions on eviction, for example entire directories. -/
abbrev Rule := List Key → List Key → Bool

def independent : Rule := fun _ _ => true

def grouped (directory : Key → Nat) : Rule := fun pool kept =>
  pool.all fun k => !(kept.any fun j => directory j == directory k) || kept.contains k

structure Fits (rule : Rule) (r : Round) (ready kept : List Key) : Prop where
  present : kept.Sublist (r.pool ready)
  protectedKeys : ∀ k ∈ r.pool ready, k ∈ r.pinned → k ∈ kept
  space : r.project.used kept ≤ r.limit
  allowed : rule (r.pool ready) kept

structure Plan where
  cost : Nat
  retained : List (List Key)
  deriving DecidableEq

def prepend (cpu : Nat) (kept : List Key) (tail : Plan) : Plan :=
  ⟨cpu + tail.cost, kept :: tail.retained⟩

/-- Competing plans must cover each request. They may pay for duplicate
    builds. Only requested outputs and already available keys can be kept. -/
inductive Run (rule : Rule) : List Key → List Round → Plan → Prop where
  | done (ready) : Run rule ready [] ⟨0, []⟩
  | step {ready kept r rs tail} (built : List Key)
      (covers : WarmReuse.Covers ready built (r.requests ready))
      (fits : Fits rule r ready kept) (later : Run rule kept rs tail) :
      Run rule ready (r :: rs) (prepend (built.map r.cpu).sum kept tail)

private def selections : List Key → List (List Key)
  | [] => [[]]
  | k :: ks =>
    let tail := selections ks
    tail ++ tail.map (k :: ·)

private theorem selections_spec (kept pool : List Key) :
    kept ∈ selections pool ↔ kept.Sublist pool := by
  induction pool generalizing kept with
  | nil => simp [selections]
  | cons k ks ih =>
    simp only [selections, List.mem_append, List.mem_map, List.sublist_cons_iff, ih]
    exact or_congr Iff.rfl ⟨fun ⟨t, sub, eq⟩ => ⟨t, eq.symm, sub⟩,
      fun ⟨t, eq, sub⟩ => ⟨t, sub, eq.symm⟩⟩

def choices (rule : Rule) (r : Round) (ready : List Key) : List (List Key) :=
  let pool := r.pool ready
  (selections pool).filter fun kept =>
    (pool.all fun k => k ∉ r.pinned ∨ k ∈ kept) &&
    decide (r.project.used kept ≤ r.limit) && rule pool kept

theorem choices_spec {rule : Rule} {r : Round} {ready kept : List Key} :
    kept ∈ choices rule r ready ↔ Fits rule r ready kept := by
  simp only [choices, List.mem_filter, selections_spec, Bool.and_eq_true, List.all_eq_true,
    decide_eq_true_eq]
  constructor
  · rintro ⟨present, ⟨guarded, space⟩, allowed⟩
    exact ⟨present, fun k hk pin => (guarded k hk).resolve_left (fun absent => absent pin),
      space, allowed⟩
  · rintro ⟨present, guarded, space, allowed⟩
    refine ⟨present, ⟨?_, space⟩, allowed⟩
    intro k hk
    by_cases pin : k ∈ r.pinned
    · exact .inr (guarded k hk pin)
    · exact .inl pin

/-- Search all legal first choices, then minimize over their best continuations.
    No numeric sentinel for an impossible budget. -/
def best (rule : Rule) (ready : List Key) : List Round → Option Plan
  | [] => some ⟨0, []⟩
  | r :: rs =>
    let cost := WarmReuse.work r.cpu ready (r.requests ready)
    let plans := (choices rule r ready).filterMap fun kept =>
      (best rule kept rs).map (prepend cost kept)
    plans.minOn? Plan.cost

variable {rule : Rule} {ready : List Key} {rs : List Round} {plan : Plan}

theorem attainable (found : best rule ready rs = some plan) : Run rule ready rs plan := by
  induction rs generalizing ready plan with
  | nil =>
    simp only [best, Option.some.injEq] at found
    exact found ▸ Run.done ready
  | cons r rs ih =>
    rw [best] at found
    obtain ⟨kept, legal, next⟩ := List.mem_filterMap.mp (List.minOn?_mem found)
    obtain ⟨tail, selected, rfl⟩ := Option.map_eq_some_iff.mp next
    rw [← WarmReuse.kept_cost]
    exact .step _ (WarmReuse.kept_covers _ _) (choices_spec.mp legal) (ih selected)

private theorem minimum {plans : List Plan} (member : plan ∈ plans) :
    ∃ opt, plans.minOn? Plan.cost = some opt ∧ opt.cost ≤ plan.cost := by
  exact ⟨_, List.minOn?_eq_some_minOn (List.ne_nil_of_mem member),
    List.apply_minOn_le_of_mem (f := Plan.cost) member⟩

/-- Every executable competitor supplies an upper bound on the returned
    cost, and guarantees that the reference actually finds a plan. -/
theorem least (run : Run rule ready rs plan) :
    ∃ opt, best rule ready rs = some opt ∧ opt.cost ≤ plan.cost := by
  induction run with
  | done ready => exact ⟨_, rfl, Nat.le_refl _⟩
  | @step ready kept r rs tail built covers fits later ih =>
    obtain ⟨opt, selected, cheaper⟩ := ih
    let cost := WarmReuse.work r.cpu ready (r.requests ready)
    have candidate : prepend cost kept opt ∈ ((choices rule r ready).filterMap fun next =>
        (best rule next rs).map (prepend cost next)) := by
      exact List.mem_filterMap.mpr ⟨kept, choices_spec.mpr fits, by rw [selected]; rfl⟩
    obtain ⟨winner, found, bound⟩ := minimum candidate
    exact ⟨winner, found, Nat.le_trans bound
      (Nat.add_le_add (WarmReuse.kept_least _ _ _ _ covers) cheaper)⟩

theorem impossible_iff : best rule ready rs = none ↔ ¬ ∃ p, Run rule ready rs p := by
  constructor
  · rintro no ⟨_, run⟩
    obtain ⟨_, yes, _⟩ := least run
    simp [no] at yes
  · intro no
    cases h : best rule ready rs with
    | none => rfl
    | some p => exact False.elim (no ⟨p, attainable h⟩)

/-- Removing only the extra grouping restrictions cannot increase the
    optimum. The same per-round project cap and pins still apply. -/
theorem finer (run : Run rule ready rs plan) :
    ∃ opt, best independent ready rs = some opt ∧ opt.cost ≤ plan.cost := by
  apply least
  induction run with
  | done ready => exact .done ready
  | step built covers fits _ ih =>
    exact .step built covers ⟨fits.present, fits.protectedKeys, fits.space, rfl⟩ ih

def enlarge (extra : Nat) (r : Round) := { r with limit := r.limit + extra }

theorem more_room (run : Run rule ready rs plan) (extra : Nat) :
    ∃ opt, best rule ready (rs.map (enlarge extra)) = some opt ∧ opt.cost ≤ plan.cost := by
  apply least
  induction run with
  | done ready => exact .done ready
  | step built covers fits _ ih =>
    exact .step built covers ⟨fits.present, fits.protectedKeys,
      Nat.le_trans fits.space (Nat.le_add_right _ extra), fits.allowed⟩ ih

/-- Sharp ceiling for savings vs a given baseline. Reserve the additional
    cost of collecting evidence, planning and deleting before claiming a win. -/
theorem saving_iff {opt : Plan} (found : best rule ready rs = some opt) (baseline extra gain : Nat) :
    (∃ other, Run rule ready rs other ∧ other.cost + extra + gain ≤ baseline) ↔
      opt.cost + extra + gain ≤ baseline := by
  constructor
  · rintro ⟨other, run, saved⟩
    obtain ⟨winner, yes, bound⟩ := least run
    have eq := Option.some.inj (yes.symm.trans found)
    subst winner
    omega
  · exact fun saved => ⟨opt, attainable found, saved⟩

end Cleanup.Offline
