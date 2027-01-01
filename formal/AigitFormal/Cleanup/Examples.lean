import AigitFormal.Cleanup.Forecast

/-! Synthetic units in GiB and CPU seconds. Both entries are eligible at
the first checkpoint. The next request can depend on which keys survived. -/
namespace Cleanup.Examples
open WarmCost (Key)
open Offline

def rust : Key := ⟨"Rust", "rustc", "test", "A", none⟩
def go : Key := ⟨"Go", "go", "test", "B", none⟩
def both := [rust, go]
def layout : Project Key := ⟨72, [⟨8, [rust]⟩, ⟨6, [go]⟩]⟩

def batch (jobs : List Key) : Round where
  requests := fun _ => jobs
  cpu := fun k => if k = rust then 300 else 20
  project := layout
  limit := 80

-- Existing keys come first in this trace, and a hit does not refresh write time.
def oldest : Rule := fun pool kept => kept == layout.sweep [] 80 pool

def cost (rule : Rule) (rs : List Round) := (best rule both rs).map Plan.cost

theorem mixed_trace :
    let rs := [batch [], batch [rust], batch [go]]
    cost oldest rs = some 320 ∧ cost (grouped (fun _ => 0)) rs = some 320 ∧
      cost independent rs = some 20 ∧ cost independent (rs.map (enlarge 6)) = some 0 := by
  decide

/-- A hit on the final binary skips the upstream job too. In this case
    keeping only the cheap binary is better than keeping the costly input. -/
theorem dependent_hit :
    let r := { batch [] with requests := fun ready => if go ∈ ready then [go] else [rust, go] }
    cost independent [batch [], r] = some 0 ∧
      cost (fun pool kept => kept == layout.sweep [] 80 pool.reverse) [batch [], r] = some 20 := by
  decide

theorem impossible_pins :
    best independent both [{ batch [] with pinned := both }] = none := by decide

private theorem missing (kept : List Key) (fits : Fits independent (batch []) both kept) :
    ∃ k ∈ both, k ∉ kept := by
  by_cases a : rust ∈ kept
  · by_cases b : go ∈ kept
    · have sub : both ⊆ kept := by simp [both, List.subset_def, a, b]
      have small : layout.used both ≤ 80 := Nat.le_trans (layout.monotone sub) fits.space
      exact False.elim ((by decide : ¬ layout.used both ≤ 80) small)
    · exact ⟨go, by simp [both], b⟩
  · exact ⟨rust, by simp [both], a⟩

/-- For *any* legal decision made before the next request is revealed, the
    same snapshot admits a continuation with arbitrarily large regret. The
    two keys have identical known rebuild costs in this theorem. -/
theorem unknown_next (price : Nat) (kept : List Key) (fits : Fits independent (batch []) both kept) :
    ∃ k ∈ both, WarmReuse.work (fun _ => price) kept [k] = price ∧
      ∃ alternative, Fits independent (batch []) both alternative ∧
        WarmReuse.work (fun _ => price) alternative [k] = 0 := by
  obtain ⟨k, member, absent⟩ := missing kept fits
  refine ⟨k, member, by simp [WarmReuse.work, absent], [k], ?_, by simp [WarmReuse.work]⟩
  apply choices_spec.mp
  simp only [both, List.mem_cons, List.not_mem_nil, or_false] at member
  rcases member with rfl | rfl <;> decide

/-! The factor two in Forecast.gap is attained. At the first checkpoint
    all candidates tie at 150. The remaining optimal costs are 300, 300, 0.
    At the last checkpoint there is no uncertainty. -/

private theorem tied_scores : Forecast.Accurate independent (batch []) both [batch [rust]]
    (fun _ => 150) 150 := by
  intro kept fits opt found
  have member := choices_spec.mpr fits
  have all : choices independent (batch []) both = [[], [go], [rust]] := by decide
  rw [all] at member
  have amount : (best independent kept [batch [rust]]).map Plan.cost = some opt.cost := by
    rw [found]
    rfl
  have values : (best independent kept [batch [rust]]).map Plan.cost = some 300 ∨
      (best independent kept [batch [rust]]).map Plan.cost = some 0 := by
    simp only [List.mem_cons, List.not_mem_nil, or_false] at member
    rcases member with rfl | rfl | rfl <;> decide
  rw [amount] at values
  simp only [Option.some.injEq] at values
  dsimp only
  omega

theorem sharp_prediction :
    Forecast.Replay independent both [batch [], batch [rust]] ⟨300, [[], []]⟩ 150 ∧
    cost independent [batch [], batch [rust]] = some 0 := by
  refine ⟨?_, by decide⟩
  have terminal : Forecast.Accurate independent (batch [rust]) [] [] (fun _ => 0) 0 := by
    intro _ _ opt found
    simp only [best, Option.some.injEq] at found
    subst opt
    exact ⟨Nat.le_refl _, Nat.le_refl _⟩
  have first : Forecast.pick independent (batch []) both (fun _ => 150) = some [] := by decide
  have last : Forecast.pick independent (batch [rust]) [] (fun _ => 0) = some [] := by decide
  exact .step _ first tied_scores (.step _ last terminal (.done []))

end Cleanup.Examples
