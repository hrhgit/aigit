import AigitFormal.Multi.Recheck
import AigitFormal.Multi.Windows
import AigitFormal.Multi.Transfer

/-!
When a single check can do several jobs, adding the separate minima can
overcount. Here one read discovers every earlier persistent change and can
also satisfy any ready checks on that same snapshot. Other checks each have
a release time and deadline. A change just after t is due at t + d.
Minimize the total on the quiet prefix (0,T], even against policies that
adapt to prior answers. After T the policy continues checking indefinitely.
-/
namespace Multi.Joint
open Windows Recheck

def silent (d horizon : Nat) (pos : 0 < d) : List Window :=
  ((List.range horizon).filter (fun t => decide (t+d ≤ horizon))).map
    fun t => ⟨t+1, t+d, by omega⟩

theorem cover_iff (d horizon : Nat) (pos : 0 < d) (xs : List Nat) :
    Covers (silent d horizon pos) xs ↔
      ∀ t, t+d ≤ horizon → ∃ k ∈ xs, t < k ∧ k ≤ t+d := by
  simp only [Covers, silent, List.mem_map, List.mem_filter, List.mem_range, decide_eq_true_eq]
  constructor
  · intro ok t before
    exact ok _ ⟨t, ⟨by omega, before⟩, rfl⟩
  · intro ok w mem
    obtain ⟨t, ⟨_, before⟩, rfl⟩ := mem
    exact ok t before

def times (p : Policy) (n : Nat) := (log p none n).map Prod.fst

private theorem entries (p : Policy) (n : Nat) :
    (times p n).Nodup ∧ ∀ k ∈ times p n, 0 < k ∧ k ≤ latest (log p none n) ∧ k ≤ n := by
  induction n with
  | zero => simp [times, log]
  | succ n ih =>
    simp only [times, log]
    split
    · simp only [List.map_cons, List.nodup_cons, latest, List.mem_cons]
      change (_ ∉ times p n ∧ (times p n).Nodup) ∧ _
      refine ⟨⟨fun mem => Nat.not_succ_le_self n (ih.2 _ mem).2.2, ih.1⟩, ?_⟩
      rintro k (rfl | old)
      · omega
      obtain ⟨pos, _, last⟩ := ih.2 k old
      omega
    · exact ⟨ih.1, fun k mem => ⟨(ih.2 k mem).1, (ih.2 k mem).2.1, Nat.le.step (ih.2 k mem).2.2⟩⟩

private theorem extends_log (p : Policy) {m n : Nat} (le : m ≤ n) :
    times p m ⊆ times p n := by
  induction le with
  | refl => exact List.Subset.refl _
  | @step n le ih =>
    intro k mem
    simp only [times, log]
    split
    · exact List.mem_cons_of_mem _ (ih mem)
    · exact ih mem

private theorem paid (p : Policy) (t n : Nat) (more : reads p t < reads p n) :
    ∃ k ∈ times p n, t < k ∧ k ≤ n := by
  induction n with
  | zero => simp [reads, log] at more
  | succ n ih =>
    have later : t < n+1 := Nat.lt_of_not_ge fun le => Nat.not_le_of_gt more (monotone p le)
    by_cases due : p (n+1) (log p none n) = true
    · exact ⟨n+1, by simp [times, log, due], later, Nat.le_refl _⟩
    have same : log p none (n+1) = log p none n := by simp [log, due]
    simp only [reads, same] at more
    obtain ⟨k, mem, early, before⟩ := ih more
    exact ⟨k, extends_log p (Nat.le_succ _) mem, early, Nat.le.step before⟩

theorem required (p : Policy) (d horizon : Nat) (pos : 0 < d) (yes : Reliable p d) :
    Covers (silent d horizon pos) (times p horizon) := by
  apply (cover_iff _ _ _ _).mpr
  intro t due
  obtain ⟨k, mem, range⟩ := paid p t (t+d) (necessary p d yes t)
  exact ⟨k, extends_log p due mem, range⟩

def follow (d : Nat) (xs : List Nat) := policy d fun i => decide (i ∈ xs)

theorem forced (d n k : Nat) (xs : List Nat) (after : 0 < k) (before : k ≤ n)
    (mem : k ∈ xs) : k ∈ times (follow d xs) n := by
  apply extends_log _ before
  cases k with
  | zero => omega
  | succ k => simp [times, log, follow, policy, mem]

/-- An extra timer check strictly between chosen checks would require an
    uncovered silent interval. The scheduler need not disable its timer. -/
theorem no_extra (d horizon : Nat) (pos : 0 < d) (xs : List Nat)
    (covered : Covers (silent d horizon pos) xs) :
    times (follow d xs) horizon ⊆ xs := by
  let p := follow d xs
  have chosen (n : Nat) (le : n+1 ≤ horizon) (due : p (n+1) (log p none n) = true) :
      n+1 ∈ xs := by
    simp only [p, follow, policy, Bool.or_eq_true, decide_eq_true_eq] at due
    rcases due with hit | tick
    · exact hit
    change latest (log p none n) + d ≤ n+1 at tick
    obtain ⟨k, mem, after, bound⟩ := (cover_iff _ _ _ _).mp covered
      (latest (log p none n)) (Nat.le_trans tick le)
    by_cases earlier : k ≤ n
    · have seen := forced d n k xs (by omega) earlier mem
      exact False.elim (Nat.not_le_of_gt after ((entries p n).2 k seen).2.1)
    exact (show k = n+1 by omega) ▸ mem
  suffices ∀ n ≤ horizon, times p n ⊆ xs from this _ (Nat.le_refl _)
  intro n
  induction n with
  | zero => simp [times, log]
  | succ n ih =>
    intro le k mem
    simp only [times, log] at mem
    split at mem
    · rename_i due
      rcases List.mem_cons.mp mem with rfl | earlier
      · exact chosen n le due
      · exact ih (by omega) earlier
    · exact ih (by omega) mem

/-- Simultaneously meet the worst-case discovery guarantee and the other
    deadlines. Minimize quiet reads over all adaptive policies meeting both. -/
theorem optimum (d horizon : Nat) (pos : 0 < d) (jobs : List Window)
    (inside : ∀ w ∈ jobs, 0 < w.ready ∧ w.due ≤ horizon) :
    let xs := plan (silent d horizon pos ++ jobs)
    let best := follow d xs
    Reliable best d ∧ Covers jobs (times best horizon) ∧ reads best horizon = xs.length ∧
      ∀ p, Reliable p d → Covers jobs (times p horizon) → reads best horizon ≤ reads p horizon := by
  intro xs best
  have lower (p : Policy) (yes : Reliable p d) (work : Covers jobs (times p horizon)) :
      xs.length ≤ reads p horizon := by
    have all : Covers (silent d horizon pos ++ jobs) (times p horizon) := by
      intro w mem
      rcases List.mem_append.mp mem with probe | job
      · exact required p d horizon pos yes w probe
      · exact work w job
    simpa [times, reads] using optimal _ _ all
  have all : Covers (silent d horizon pos ++ jobs) xs := feasible _
  have probes : Covers (silent d horizon pos) xs :=
    fun w mem => all w (List.mem_append_left jobs mem)
  have work : Covers jobs (times best horizon) := by
    intro w mem
    obtain ⟨k, chosen, lo, hi⟩ := all w (List.mem_append_right _ mem)
    obtain ⟨after, before⟩ := inside w mem
    exact ⟨k, forced d horizon k xs (by omega) (by omega) chosen, lo, hi⟩
  have yes : Reliable best d := sufficient _ pos _
  have upper : reads best horizon ≤ xs.length := by
    simpa only [Transfer.unit_cost, times, List.length_map, reads] using
      Transfer.lower (fun _ => 1) _ _ (entries best horizon).1 (no_extra d horizon pos xs probes)
  exact ⟨yes, work, Nat.le_antisymm upper (lower best yes work),
    fun p h ok => Nat.le_trans upper (lower p h ok)⟩

theorem examples :
    let probes := silent 4 8 (by decide)
    plan probes = [4,8] ∧
    plan (probes ++ [⟨2,3,by decide⟩, ⟨6,7,by decide⟩]) = [3,7] ∧
    plan (probes ++ [⟨3,3,by decide⟩, ⟨8,8,by decide⟩]) = [3,7,8] := by
  simp [silent, plan, witnesses, first, later, List.range_succ]

end Multi.Joint
