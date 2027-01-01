import AigitFormal.Multi.Ready

/-!
Worst-case witnesses with an actual queue. In each round of n slots,
every source becomes ready together. The last key always goes last.
The queue is empty before the first round and after the last.
-/
namespace Multi.Ready
open Wake

private theorem fresh (xs : List Nat) (nd : xs.Nodup) :
    Transfer.missing [] xs = xs := by
  induction xs with
  | nil => rfl
  | cons x xs ih =>
    obtain ⟨new, rest⟩ := List.nodup_cons.mp nd
    simp [Transfer.missing, ih rest, new]

/-- Wake all n sources at the beginning of each full round. -/
def waves (n fromTick stop : Nat) : Wakes := fun t =>
  if fromTick ≤ t ∧ t < stop ∧ (t - fromTick) % n = 0 then List.range n else []

private theorem inc (x n : Nat) (pos : 0 < n) :
    (x+1) % n = if x % n + 1 = n then 0 else x % n + 1 := by
  rw [← Nat.mod_add_mod]
  have h := Nat.mod_lt x pos
  split
  · rename_i eq
    rw [eq, Nat.mod_self]
  · exact Nat.mod_eq_of_lt (by omega)

private theorem schedule (n a b : Nat) (pos : 0 < n) (finish : (b-a) % n = 0)
    (t : Nat) :
    queue (waves n a b) t =
      if a ≤ t ∧ t < b then (List.range n).drop ((t-a) % n) else [] := by
  have full := fresh _ (List.nodup_range (n := n))
  induction t with
  | zero =>
    rw [queue]
    simp only [waves, admit, Nat.zero_sub, Nat.zero_mod, and_true, List.nil_append, List.drop_zero]
    split <;> simp [full, Transfer.missing]
  | succ t ih =>
    rw [queue, ih]
    by_cases now : a ≤ t ∧ t < b
    · have next : (t+1-a) % n = if (t-a) % n + 1 = n then 0 else (t-a) % n + 1 := by
        rw [show t+1-a = t-a+1 by omega, inc _ _ pos]
      simp only [ite_eq_left now, List.tail_drop, waves, admit, next]
      by_cases last : (t-a) % n + 1 = n
      · simp only [last, ↓reduceIte, and_true, List.drop_zero, List.nil_append,
          List.drop_of_length_le (by simp : (List.range n).length ≤ n)]
        split <;> simp [full, Transfer.missing]
      · have inside : a ≤ t + 1 ∧ t + 1 < b := by
          have ne : t+1 ≠ b := by
            intro eq
            rw [eq, finish, ite_eq_right last] at next
            omega
          omega
        simp [last, inside.1, inside.2, Transfer.missing]
    · have entry : a ≤ t+1 ∧ t+1 < b → t+1 = a := by omega
      rw [ite_eq_right now]
      by_cases here : a ≤ t+1 ∧ t+1 < b
      · simp [waves, admit, entry here, show a < b by omega, full]
      · simp [waves, admit, here, show ¬ (a ≤ t+1 ∧ t+1 < b ∧ (t+1-a) % n = 0) by grind,
          Transfer.missing]

theorem last_slot (n a b : Nat) (pos : 0 < n) (finish : (b-a) % n = 0)
    (t : Nat) :
    (queue (waves n a b) t).head? = some (n-1) ↔
      a ≤ t ∧ t < b ∧ (t+1-a) % n = 0 := by
  rw [schedule _ _ _ pos finish]
  by_cases now : a ≤ t ∧ t < b
  · rw [ite_eq_left now, List.head?_drop, List.getElem?_range (Nat.mod_lt _ pos),
        show t+1-a = t-a+1 by omega, inc _ _ pos, Option.some.injEq]
    split <;> omega
  · rw [ite_eq_right now]
    simp
    omega

/-- With a slow link the signal arrives at b. Otherwise a disconnected
    receiver starts by waiting n slots for registration. -/
private def first (n b : Nat) := if n < b then b else 0

private def initial (n b : Nat) : State :=
  if n < b then step (idleAt 0) .publish else { revision := 1 }

private def slow (n b t : Nat) : Action :=
  if t+1 = max n b then (if n < b then .deliver else .serve)
  else if t+1 = max n b + n ∨ t+1 = max n b + 2*n then .serve else .idle

private def phase (n b t : Nat) : State :=
  if t < max n b then initial n b
  else if t < max n b + n then ⟨1, 0, 0, true, false, true⟩
  else if t < max n b + 2*n then ⟨1, 1, 0, true, false, false⟩
  else idleAt 1

private theorem timetable (n b t : Nat) (pos : 0 < n) :
    trace (initial n b) (slow n b) t = phase n b t := by
  induction t with
  | zero => simp [trace, phase, show 0 < max n b by omega]
  | succ t ih =>
    rw [trace, ih]
    unfold phase slow initial
    (repeat' split) <;> first | rfl | omega

private theorem needs (n b t : Nat) (pos : 0 < n) :
    Required (initial n b) (slow n b) t ↔ first n b ≤ t ∧ t < max n b + 2*n := by
  unfold Required
  rw [timetable _ _ _ pos]
  unfold phase initial first
  (repeat' split) <;> simp [NeedsService, step, idleAt] <;> omega

private theorem finish (n b : Nat) :
    (max n b + 2*n - first n b) % n = 0 := by
  unfold first
  split
  · rw [show max n b + 2*n - b = 2*n by omega, Nat.mul_mod_left]
  · rw [show max n b + 2*n - 0 = 3*n by omega, Nat.mul_mod_left]

private theorem boundary (n b t : Nat) (pos : 0 < n) :
    (queue (waves n (first n b) (max n b + 2*n)) t).head? = some (n-1) ↔
      slow n b t = .serve := by
  rw [last_slot _ _ _ pos (finish _ _)]
  have periods (x : Nat) (lo : 0 < x) (hi : x ≤ 3*n) :
      x % n = 0 ↔ x = n ∨ x = 2*n ∨ x = 3*n := by
    constructor
    · intro eq
      by_cases lt : x < n
      · rw [Nat.mod_eq_of_lt lt] at eq
        omega
      rw [Nat.mod_eq_sub_mod (by omega : x ≥ n)] at eq
      by_cases lt : x-n < n
      · rw [Nat.mod_eq_of_lt lt] at eq
        omega
      rw [Nat.mod_eq_sub_mod (by omega : x-n ≥ n)] at eq
      by_cases lt : x-n-n < n
      · rw [Nat.mod_eq_of_lt lt] at eq
        omega
      omega
    · rintro (rfl|rfl|rfl) <;> simp [Nat.mul_mod_left]
  by_cases active : first n b ≤ t ∧ t < max n b + 2*n
  · rw [periods (t+1-first n b) (by omega) (by unfold first; split <;> omega)]
    unfold slow first
    unfold first at active
    (repeat' split) <;> simp_all <;> omega
  · unfold slow first
    unfold first at active
    (repeat' split) <;> simp_all <;> omega

private theorem scheduled (n b : Nat) (pos : 0 < n) :
    Scheduled (waves n (first n b) (max n b + 2*n)) (List.range n) (n-1) 0 b
      (initial n b) (slow n b) := by
  have member : n-1 ∈ List.range n := List.mem_range.mpr (by omega)
  refine ⟨?_, ?_, ?_, ?_, ?_, ⟨?_, ?_⟩, ?_⟩
  · intro i
    unfold waves
    split <;> simp
  · unfold initial
    split <;> simp [Valid, idleAt, step]
  · unfold initial
    split <;> simp [Latency.Restored, idleAt, step]
  · intro t _
    unfold slow
    (repeat' split) <;> simp
  · intro t _
    rw [timetable _ _ _ pos]
    intro s pending _
    have delay : n < b ∧ t < b := by
      unfold s phase initial at pending
      (repeat' split at pending) <;> first | contradiction | omega
    exact ⟨b-1, by omega, by omega, by simp [slow, Nat.sub_add_cancel (by omega : 1 ≤ b),
      Nat.max_eq_right (by omega : n ≤ b), delay.1]⟩
  · intro need
    obtain ⟨begun, todo⟩ := (needs n b 0 pos).mp need
    simp [waves, begun, todo, member]
  · intro t _ need new
    obtain ⟨begun, todo⟩ := (needs n b _ pos).mp need
    have tick : (t+1-first n b) % n = 0 := by
      rcases new with earlier | head
      · rw [needs _ _ _ pos] at earlier
        rw [show t+1-first n b = 0 by omega, Nat.zero_mod]
      · exact ((last_slot _ _ _ pos (finish _ _) t).mp head).2.2
    simp [waves, begun, todo, tick, member]
  · intro i _
    exact (boundary n b i pos).mp

/-- No smaller uniform bound is valid for this queue. If the link is
    slower, the first stage spends b slots on notification. Otherwise the
    first stage spends n slots on registration. Reading and applying then
    each take n slots, without further network waits. -/
theorem tight (n b : Nat) (pos : 0 < n) :
    ∃ w init plan, Scheduled w (List.range n) (n-1) 0 b init plan ∧
      init.revision = 1 ∧
      (∀ t < max n b + 2*n, (trace init plan t).applied = 0) ∧
      (trace init plan (max n b + 2*n)).applied = 1 := by
  refine ⟨_, _, _, scheduled n b pos, ?_, ?_, ?_⟩
  · unfold initial
    split <;> rfl
  · intro t lt
    rw [timetable _ _ _ pos]
    unfold phase initial
    (repeat' split) <;> first | rfl | omega
  · rw [timetable _ _ _ pos]
    unfold phase
    (repeat' split) <;> first | rfl | omega

end Multi.Ready

namespace Multi.Latency
open Wake

/-- Equal budgets give the original three-stage worst case. -/
theorem tight (b : Nat) (pos : 0 < b) :
    ∃ init plan, Valid init ∧ Restored init ∧ Within init plan 0 b b ∧ init.revision = 1 ∧
      (∀ t < 3*b, (trace init plan t).applied = 0) ∧ (trace init plan (3*b)).applied = 1 := by
  obtain ⟨_, init, plan, ok, rev, late, final⟩ := Ready.tight b b pos
  have total : max b b + 2*b = 3*b := by omega
  rw [total] at late final
  exact ⟨init, plan, ok.valid, ok.clean, by simpa using Ready.within ok, rev, late, final⟩

end Multi.Latency
