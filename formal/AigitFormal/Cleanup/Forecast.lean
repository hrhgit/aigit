import AigitFormal.Cleanup.Optimal

/-!
How far can a sequence of local choices be from the offline optimum?
Estimate the *remaining* optimal CPU cost after each possible retention
decision. The current batch has already been paid for. Error bounds may
differ at every visited checkpoint. No independence assumption is needed.
-/
namespace Cleanup.Forecast
open WarmCost (Key)
open Offline

abbrev Estimate := List Key → Nat

def pick (rule : Rule) (r : Round) (ready : List Key) (score : Estimate) :=
  (choices rule r ready).minOn? score

theorem pick_spec {rule : Rule} {r : Round} {ready kept : List Key} {score : Estimate}
    (selected : pick rule r ready score = some kept) :
    Fits rule r ready kept ∧ ∀ other, Fits rule r ready other → score kept ≤ score other := by
  unfold pick at selected
  refine ⟨choices_spec.mp (List.minOn?_mem selected), ?_⟩
  intro other legal
  rw [← List.minOn_eq_of_minOn?_eq_some selected]
  exact List.apply_minOn_le_of_mem (choices_spec.mpr legal)

/-- Bound both directions on *all* feasible alternatives at the current
    checkpoint, not just the choice the predictor happened to make. -/
def Accurate (rule : Rule) (r : Round) (ready : List Key) (rs : List Round)
    (score : Estimate) (error : Nat) : Prop :=
  ∀ kept, Fits rule r ready kept → ∀ opt, best rule kept rs = some opt →
    opt.cost ≤ score kept + error ∧ score kept ≤ opt.cost + error

/-- The trace must finish: a choice with no feasible continuation is not
    covered by a finite error guarantee. The last index sums local errors. -/
inductive Replay (rule : Rule) : List Key → List Round → Plan → Nat → Prop where
  | done (ready) : Replay rule ready [] ⟨0, []⟩ 0
  | step {ready kept r rs tail error laterError} (score : Estimate)
      (selected : pick rule r ready score = some kept)
      (bound : Accurate rule r ready rs score error)
      (later : Replay rule kept rs tail laterError) :
      Replay rule ready (r :: rs)
        (prepend (WarmReuse.work r.cpu ready (r.requests ready)) kept tail) (error + laterError)

variable {rule : Rule} {ready : List Key} {rs : List Round} {plan : Plan} {error : Nat}

theorem legal (path : Replay rule ready rs plan error) : Run rule ready rs plan := by
  induction path with
  | done ready => exact .done ready
  | step _ selected _ _ ih =>
    rw [← WarmReuse.kept_cost]
    exact .step _ (WarmReuse.kept_covers _ _) (pick_spec selected).1 ih

theorem cumulative (path : Replay rule ready rs plan error) {other : Plan}
    (competitor : Run rule ready rs other) : plan.cost ≤ other.cost + 2 * error := by
  induction path generalizing other with
  | done ready => simp
  | @step ready kept r rs tail error laterError score selected bound later ih =>
    cases competitor with
    | @step _ alternative _ _ rest built covers fits next =>
      obtain ⟨safe, cheapest⟩ := pick_spec selected
      obtain ⟨ours, found, _⟩ := least (legal later)
      obtain ⟨theirs, known, noMore⟩ := least next
      have actual := (bound kept safe ours found).1
      have estimate := (bound alternative fits theirs known).2
      have pickLe := cheapest alternative fits
      have remaining := ih (attainable found)
      have current := WarmReuse.kept_least r.cpu ready built (r.requests ready) covers
      simp only [prepend]
      omega

/-- A direct comparison against the exact reference, including the zero-error case. -/
theorem gap (path : Replay rule ready rs plan error) :
    ∃ opt, best rule ready rs = some opt ∧
      opt.cost ≤ plan.cost ∧ plan.cost ≤ opt.cost + 2 * error := by
  obtain ⟨opt, found, lower⟩ := least (legal path)
  exact ⟨opt, found, lower, cumulative path (attainable found)⟩

end Cleanup.Forecast
