/-!
# Scheduling tests without fixed places

`docs/plan-native/test-scheduling.md`. Time goes in steps. In each step a core does one unit of
work, and a job is given at most one core. `run t i` says that job `i` got a core in step `t`; it is
an arbitrary function, so the theorems hold for every policy that meets the stated conditions.

* `places_block`: with `k` places and no way to give one up, `k` long jobs that start first keep a
  short job waiting until one of them ends. This holds for every order, even with perfect estimates.
* `wait_bound`: if whenever a job waits the cores are busy with jobs that have used less than `B`,
  its total wait is at most (other jobs) * `B` / cores, however long those jobs are. Core steps that
  leak to jobs past `B`, as with a mild `nice`, are added on top.
* `least_served_wait`: with least-used-first `B` is the job's own length.
* `all_finish`: if some unfinished job always runs, everything is done after as many steps as there
  is work. `share_finishes`: a job that gets one step in every `P` ends within length * `P` steps.
* `merged_verdict`: requests with equal keys can share one run if the key covers everything the test
  reads. `missing_input_wrong_verdict`: without that they cannot.
* `new_failure_covered`: running a part here and handing over the rest loses no new failure if the
  read sets are complete. `missing_read_lost_failure`: without that it can.

Not modelled: memory, jobs that use several cores, two jobs wanting one build directory, caches,
and tests that read the clock.
-/

namespace TestSchedule

/-- Work done on job `i` before step `t`. -/
def got (run : Nat → Nat → Bool) : Nat → Nat → Nat
  | 0, _ => 0
  | t + 1, i => got run t i + (run t i).toNat

/-- Number of steps before `t` in which `w` holds. -/
def count (w : Nat → Bool) : Nat → Nat
  | 0 => 0
  | t + 1 => count w t + (w t).toNat

def sumTo (f : Nat → Nat) : Nat → Nat
  | 0 => 0
  | t + 1 => sumTo f t + f t

section Wait

variable (run : Nat → Nat → Bool)

/-- Jobs of `l` that run in step `t` and have used less than `B`. -/
def light (B : Nat) (l : List Nat) (t : Nat) : Nat :=
  (l.filter fun i => run t i && decide (got run t i < B)).length

/-- Work done on the jobs of `l`, counting at most `B` for each. -/
def capped (B : Nat) (l : List Nat) (t : Nat) : Nat :=
  (l.map fun i => min (got run t i) B).sum

theorem capped_le (B : Nat) (l : List Nat) (t : Nat) : capped run B l t ≤ l.length * B := by
  induction l with
  | nil => simp [capped]
  | cons i l ih =>
    simp only [capped, List.map_cons, List.sum_cons, List.length_cons, Nat.succ_mul] at *
    have := Nat.min_le_right (got run t i) B
    omega

theorem capped_step (B : Nat) (l : List Nat) (t : Nat) :
    capped run B l t + light run B l t ≤ capped run B l (t + 1) := by
  induction l with
  | nil => simp [capped, light]
  | cons i l ih =>
    have hf : light run B (i :: l) t =
        light run B l t + (run t i && decide (got run t i < B)).toNat := by
      cases hp : run t i && decide (got run t i < B) <;> simp only [light, List.filter_cons, hp] <;>
        simp
    have e : min (got run t i) B + (run t i && decide (got run t i < B)).toNat ≤
        min (got run (t + 1) i) B := by
      by_cases hb : got run t i < B <;> cases h : run t i <;> simp [got, h, hb] <;> omega
    rw [hf]
    simp only [capped, List.map_cons, List.sum_cons] at *
    omega

/-- `w` marks the steps in which the job waits, `l` holds the other jobs, `C` is the core count. -/
theorem wait_bound (C B : Nat) (l : List Nat) (w : Nat → Bool) (leak : Nat → Nat) (T : Nat)
    (busy : ∀ t, t < T → w t = true → C ≤ light run B l t + leak t) :
    C * count w T ≤ l.length * B + sumTo leak T := by
  have key : ∀ t, t ≤ T → C * count w t ≤ capped run B l t + sumTo leak t := by
    intro t
    induction t with
    | zero => intro _; simp [count]
    | succ t ih =>
      intro ht
      have h1 := ih (by omega)
      have h2 := capped_step run B l t
      simp only [count, sumTo, Nat.mul_add]
      cases hw : w t with
      | false => simp; omega
      | true =>
        have := busy t (by omega) hw
        simp; omega
  have := key T (Nat.le_refl T)
  have := capped_le run B l T
  omega

theorem filter_mono {l : List Nat} {p q : Nat → Bool}
    (h : ∀ i, p i = true → q i = true) : (l.filter p).length ≤ (l.filter q).length := by
  induction l with
  | nil => simp
  | cons i l ih =>
    cases hp : p i <;> cases hq : q i <;> simp [hp, hq] <;>
      first | omega | (have := h i hp; simp [hq] at this)

/-- Least used first: when job `j`, of length `s`, waits, every core has a job that has used no more
than `j` has. -/
theorem least_served_wait (C s j : Nat) (l : List Nat) (w : Nat → Bool) (T : Nat)
    (busy : ∀ t, t < T → w t = true → got run t j < s ∧
      C ≤ (l.filter fun i => run t i && decide (got run t i ≤ got run t j)).length) :
    C * count w T ≤ l.length * s := by
  have h := wait_bound run C s l w (fun _ => 0) T (by
    intro t ht hw
    obtain ⟨hs, hc⟩ := busy t ht hw
    refine Nat.le_trans hc (Nat.le_trans (filter_mono ?_) (Nat.le_add_right _ _))
    intro i hi
    simp only [Bool.and_eq_true, decide_eq_true_eq] at *
    exact ⟨hi.1, by omega⟩)
  have z : ∀ n, sumTo (fun _ => 0) n = 0 := by
    intro n; induction n with
    | zero => rfl
    | succ n ih => simp [sumTo, ih]
  rw [z] at h
  exact h

end Wait

section Places

/-- Jobs `0 … k-1` are `L` long, job `k` is the short one. At most `k` jobs run at once, a started
job keeps its place until it ends, and the long jobs took the places first. Then the short job gets
nothing before step `L`. The choice of what to run next is free. -/
theorem places_block (run : Nat → Nat → Bool) (k L : Nat)
    (places : ∀ t, ((List.range (k + 1)).filter (run t)).length ≤ k)
    (keeps : ∀ t i, i < k → run t i = true → got run (t + 1) i < L → run (t + 1) i = true)
    (first : ∀ i, i < k → run 0 i = true) :
    ∀ t, t < L → run t k = false := by
  have long : ∀ t, t < L → ∀ i, i < k → run t i = true ∧ got run t i = t := by
    intro t
    induction t with
    | zero => intro _ i hi; exact ⟨first i hi, rfl⟩
    | succ t ih =>
      intro ht i hi
      obtain ⟨hr, hg⟩ := ih (by omega) i hi
      have hg' : got run (t + 1) i = t + 1 := by simp [got, hr, hg]
      exact ⟨keeps t i hi hr (by omega), hg'⟩
  intro t ht
  cases h : run t k with
  | false => rfl
  | true =>
    have all : (List.range (k + 1)).filter (run t) = List.range (k + 1) := by
      rw [List.filter_eq_self]
      intro i hi
      have hi' := List.mem_range.mp hi
      by_cases e : i = k
      · rw [e]; exact h
      · exact (long t ht i (by omega)).1
    have := places t
    rw [all, List.length_range] at this
    omega

end Places

section Finish

variable (run : Nat → Nat → Bool) (size : Nat → Nat)

/-- Work left on the jobs of `l`. -/
def left (l : List Nat) (t : Nat) : Nat := (l.map fun i => size i - got run t i).sum

theorem left_le (l : List Nat) (t : Nat) : left run size l (t + 1) ≤ left run size l t := by
  induction l with
  | nil => simp [left]
  | cons i l ih => simp only [left, List.map_cons, List.sum_cons, got] at *; omega

theorem left_lt (l : List Nat) (t i : Nat) (hi : i ∈ l) (hr : run t i = true)
    (hu : got run t i < size i) : left run size l (t + 1) < left run size l t := by
  induction l with
  | nil => simp at hi
  | cons a l ih =>
    have hl := left_le run size l t
    simp only [left, List.map_cons, List.sum_cons, got] at *
    rcases List.mem_cons.mp hi with rfl | h
    · simp [hr]; omega
    · have := ih h; omega

/-- If some unfinished job runs whenever there is one, all of `l` is done after `total` steps. -/
theorem all_finish (l : List Nat)
    (works : ∀ t, left run size l t ≠ 0 → ∃ i, i ∈ l ∧ run t i = true ∧ got run t i < size i) :
    ∀ i, i ∈ l → size i ≤ got run (l.map size).sum i := by
  have down : ∀ t, left run size l t ≤ (l.map size).sum - t := by
    intro t
    induction t with
    | zero => simp [left, got]
    | succ t ih =>
      by_cases h : left run size l t = 0
      · have := left_le run size l t; omega
      · obtain ⟨i, hi, hr, hu⟩ := works t h
        have := left_lt run size l t i hi hr hu
        omega
  have zero : left run size l (l.map size).sum = 0 := by have := down (l.map size).sum; omega
  have each : ∀ (m : List Nat) (t : Nat), left run size m t = 0 → ∀ i, i ∈ m → size i ≤ got run t i := by
    intro m t
    induction m with
    | nil => intro _ i hi; simp at hi
    | cons a m ih =>
      intro h i hi
      simp only [left, List.map_cons, List.sum_cons] at h ih
      rcases List.mem_cons.mp hi with rfl | h'
      · omega
      · exact ih (by omega) i h'
  exact each l _ zero

theorem got_mono (i : Nat) {a b : Nat} (h : a ≤ b) : got run a i ≤ got run b i := by
  induction h with
  | refl => exact Nat.le_refl _
  | step _ ih => simp only [got]; omega

/-- New jobs may keep coming. A job that still gets one step in every `P` ends in time. -/
theorem share_finishes (i P : Nat)
    (share : ∀ t, ∃ u, t ≤ u ∧ u < t + P ∧ run u i = true) (s : Nat) : s ≤ got run (s * P) i := by
  induction s with
  | zero => simp
  | succ s ih =>
    obtain ⟨u, h1, h2, h3⟩ := share (s * P)
    have a := got_mono run i h1
    have b := got_mono run i (show u + 1 ≤ (s + 1) * P by rw [Nat.succ_mul]; omega)
    simp only [got, h3, Bool.toNat_true] at b
    omega

end Finish

section Merge

variable {File Content Key : Type}

/-- The verdict depends only on the files in `reads`. -/
def ReadsOnly (verdict : (File → Content) → Bool) (reads : File → Prop) : Prop :=
  ∀ a b : File → Content, (∀ f, reads f → a f = b f) → verdict a = verdict b

/-- Two requests with the same key get the same verdict, so one run can answer both. -/
theorem merged_verdict (verdict : (File → Content) → Bool) (reads : File → Prop)
    (key : (File → Content) → Key) (only : ReadsOnly verdict reads)
    (covers : ∀ a b, key a = key b → ∀ f, reads f → a f = b f)
    (a b : File → Content) (same : key a = key b) : verdict a = verdict b :=
  only a b (covers a b same)

/-- A key that misses a file the test reads gives one request the other's verdict. -/
theorem missing_input_wrong_verdict :
    ∃ (verdict : (Bool → Bool) → Bool) (key : (Bool → Bool) → Bool) (a b : Bool → Bool),
      key a = key b ∧ verdict a = true ∧ verdict b = false :=
  ⟨fun v => v true, fun v => v false, fun _ => true, fun f => !f, rfl, rfl, rfl⟩

end Merge

section Scope

variable {Test File Content : Type}

/-- Every test that passed before the change and fails after it was run here or handed over. -/
theorem new_failure_covered (verdict : Test → (File → Content) → Bool) (reads : Test → File → Prop)
    (only : ∀ x, ReadsOnly (verdict x) (reads x)) (before after : File → Content)
    (here handed : Test → Prop)
    (split : ∀ x f, reads x f → before f ≠ after f → here x ∨ handed x)
    (x : Test) (ok : verdict x before = true) (bad : verdict x after = false) :
    here x ∨ handed x := by
  apply Classical.byContradiction
  intro no
  have same : verdict x before = verdict x after := only x before after (by
    intro f hf
    apply Classical.byContradiction
    intro ne
    exact no (split x f hf ne))
  rw [ok, bad] at same
  exact Bool.noConfusion same

/-- With a read missing from the record, a new failure is run by nobody. -/
theorem missing_read_lost_failure :
    ∃ (verdict : (Unit → Bool) → Bool) (recorded : Unit → Prop) (before after : Unit → Bool)
      (run : Prop), (∀ f, recorded f → before f ≠ after f → run) ∧
      verdict before = true ∧ verdict after = false ∧ ¬ run :=
  ⟨fun v => v (), fun _ => False, fun _ => true, fun _ => false, False,
    fun _ h _ => h, rfl, rfl, id⟩

end Scope

end TestSchedule
