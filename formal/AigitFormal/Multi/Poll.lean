import Std

/-!
Time is measured in ticks. A publication immediately after a read at t
is invisible to that read. D is the entire budget for discovery. Reads are
instantaneous and reliable and there is no side channel. Query 0 is the
known baseline, so the paid queries are numbered from 1.
-/
namespace Multi.Poll

def Ordered (q : Nat → Nat) : Prop := q 0 = 0 ∧ ∀ i, q i < q (i + 1)

def Discovers (q : Nat → Nat) (d : Nat) : Prop :=
  ∀ t, ∃ i, t < q i ∧ q i ≤ t + d

theorem monotone (q : Nat → Nat) (order : Ordered q) {i j : Nat} (le : i ≤ j) :
    q i ≤ q j := by
  induction le with
  | refl => exact Nat.le_refl _
  | @step j _ ih => exact Nat.le_trans ih (Nat.le_of_lt (order.2 j))

/-- The change right after q i misses the deadline if the gap is too long. -/
theorem gap_iff (q : Nat → Nat) (order : Ordered q) (d : Nat) :
    Discovers q d ↔ ∀ i, q (i+1) ≤ q i + d := by
  constructor
  · intro timely i
    obtain ⟨j, later, deadline⟩ := timely (q i)
    have next : i + 1 ≤ j := Nat.lt_of_not_ge fun le =>
      (Nat.not_lt_of_ge (monotone q order le)) later
    exact Nat.le_trans (monotone q order next) deadline
  · intro gaps t
    induction t with
    | zero => exact ⟨1, order.1 ▸ order.2 0, by simpa [order.1] using gaps 0⟩
    | succ t ih =>
      obtain ⟨i, later, deadline⟩ := ih
      by_cases equal : q i = t+1
      · exact ⟨i+1, by rw [← equal]; exact order.2 i, by simpa [equal] using gaps i⟩
      · exact ⟨i, by omega, by omega⟩

def periodic (d i : Nat) := i * d

theorem periodic_optimal (d : Nat) (positive : 0 < d) :
    Ordered (periodic d) ∧ Discovers (periodic d) d ∧
    ∀ q, Ordered q → Discovers q d → ∀ i, q i ≤ periodic d i := by
  have ordered : Ordered (periodic d) := by
    refine ⟨Nat.zero_mul _, fun i => ?_⟩
    simp [periodic, Nat.succ_mul, positive]
  refine ⟨ordered, (gap_iff _ ordered _).mpr (by simp [periodic, Nat.succ_mul]), ?_⟩
  intro q order timely i
  have gaps := (gap_iff q order d).mp timely
  induction i with
  | zero => simp [periodic, order.1]
  | succ i ih =>
    rw [periodic, Nat.succ_mul]
    exact Nat.le_trans (gaps i) (Nat.add_le_add_right ih _)

/-- In (0,T], exactly floor(T/D) paid reads are necessary and sufficient
    for an indefinitely running service. A change near T may be read later. -/
theorem minimum_count (d t : Nat) (positive : 0 < d) :
    (∀ q, Ordered q → Discovers q d → q (t / d) ≤ t) ∧
    periodic d (t / d) ≤ t ∧ t < periodic d (t / d + 1) := by
  have bound := Nat.div_mul_le_self t d
  exact ⟨fun q h good => Nat.le_trans ((periodic_optimal d positive).2.2 q h good _) bound,
    bound, (Nat.div_lt_iff_lt_mul positive).mp (Nat.lt_succ_self _)⟩

theorem zero_delay_impossible (q : Nat → Nat) : ¬ Discovers q 0 := by
  intro h
  obtain ⟨i, after, before⟩ := h 0
  omega

/-- Even without a finite delay requirement, stopping after a final
    observation loses the ability to distinguish a later publication. -/
def answers (changedAfter : Option Nat) (atTime : Nat) : Bool :=
  match changedAfter with
  | none => false
  | some t => decide (t < atTime)

theorem finite_queries_insufficient (qs : List Nat) (decideChanged : List Bool → Bool) :
    ∃ t, qs.map (answers none) = qs.map (answers (some t)) ∧
      ¬ (decideChanged (qs.map (answers none)) = false ∧
         decideChanged (qs.map (answers (some t))) = true) := by
  let t := qs.sum
  have same : qs.map (answers none) = qs.map (answers (some t)) := by
    apply List.map_congr_left
    intro x hx
    have bound : x ≤ t := by
      unfold t
      induction qs with
      | nil => contradiction
      | cons a rest ih =>
        simp only [List.mem_cons] at hx
        simp only [List.sum_cons]
        rcases hx with rfl | mem
        · omega
        · have := ih mem
          omega
    simp [answers, Nat.not_lt_of_ge bound]
  exact ⟨t, same, by rw [same]; simp⟩

end Multi.Poll
