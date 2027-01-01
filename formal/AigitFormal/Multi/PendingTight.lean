import AigitFormal.Multi.Pending
import AigitFormal.Multi.ReadyTight

/-!
The time bound for an already verified prefix is sharp for every queue size,
grant width, and backlog size. Each source really does go to the same FIFO.
A grant always applies the next prefix, even when the last grant is partial.
-/
namespace Multi.Pending

private theorem turns (t n : Nat) (pos : 0 < n) :
    (t+1) / n = if (t+1) % n = 0 then t/n + 1 else t/n := by
  have lo := Nat.div_mul_le_self t n
  have hi := Nat.lt_mul_div_succ t pos
  rw [Nat.mul_comm] at hi
  split
  · rename_i done
    have eq := Nat.mod_add_div' (t+1) n
    rw [done, Nat.zero_add] at eq
    have more : t/n < (t+1)/n := Nat.lt_of_not_ge (fun h => by
      have := Nat.mul_le_mul_right n h
      omega)
    have after : (t/n+1)*n ≤ ((t+1)/n)*n := Nat.mul_le_mul_right n more
    have same : t+1 = (t/n+1)*n := by omega
    rw [same, Nat.mul_div_cancel _ pos]
  · rename_i unfinished
    apply Nat.div_eq_of_lt_le (Nat.le.step lo)
    have ne : t+1 ≠ (t/n+1)*n := by
      intro eq
      exact unfinished (eq ▸ Nat.mul_mod_left _ _)
    omega

private def endTick (n width k : Nat) := ((k + width - 1) / width) * n

private theorem timed (n width k t : Nat) (pos : 0 < n) (enough : 0 < width) :
    k ≤ (t / n) * width ↔ endTick n width k ≤ t := by
  rw [← Background.fits_iff, Background.required_processes _ _ _ enough, Nat.le_div_iff_mul_le pos]
  rfl

private def grants (n width k t : Nat) : Action :=
  if t < endTick n width k ∧ (t+1) % n = 0 then .work else .idle

variable {E S : Type} (apply : S → E → S) (initial : S) (journal : List E) (owner n width : Nat)

private def prefixAt (t : Nat) : Slot S :=
  let k := journal.length
  let done := min k (t / n * width)
  ⟨⟨done, (journal.take done).foldl apply initial⟩, k⟩

private theorem execute (t : Nat) (pos : 0 < n) (enough : 0 < width) :
    prefixAt apply initial journal n width (t+1) =
      step apply journal owner width (prefixAt apply initial journal n width t)
        (grants n width journal.length t) := by
  let s := prefixAt apply initial journal n width t
  have ok : Coalesce.Expected apply initial journal s.saved :=
    ⟨Nat.min_le_left _ _, rfl⟩
  have le : s.saved.cursor ≤ min s.target (s.saved.cursor + width) :=
    Nat.le_min.mpr ⟨ok.1, Nat.le_add_right _ _⟩
  by_cases done : endTick n width journal.length ≤ t
  · have old := (timed n width _ t pos enough).mpr done
    have next := (timed n width _ (t+1) pos enough).mpr (Nat.le.step done)
    simp [prefixAt, grants, Nat.not_lt_of_ge done, step, Nat.min_eq_left old, Nat.min_eq_left next]
  · by_cases hit : (t+1) % n = 0
    · have hit' : grants n width journal.length t = .work := by
        simp [grants, Nat.lt_of_not_ge done, hit]
      rw [hit', step, grant, Coalesce.prefix_effects apply initial journal _ ok _ le]
      have more : t / n * width < journal.length :=
        Nat.lt_of_not_ge (fun h => done ((timed _ _ _ _ pos enough).mp h))
      simp [s, prefixAt, turns _ _ pos, hit, Nat.succ_mul, Nat.min_eq_right (Nat.le_of_lt more)]
    · simp [prefixAt, grants, hit, step, turns _ _ pos]

/-- No time before n × ceil(k / width) suffices in the worst case. The
    same witness covers an empty backlog, whose deadline is tick zero. -/
theorem tight (pos : 0 < n) (enough : 0 < width) :
    let k := journal.length
    let due := ((k + width - 1) / width) * n
    ∃ (w : Ready.Wakes) (path : Nat → Slot S) (plan : Nat → Action),
      (path 0).saved = ⟨0, initial⟩ ∧ (path 0).target = k ∧
      Valid apply initial journal (path 0) ∧ (∀ i, w i ⊆ List.range n) ∧
      (∀ i, plan i ≠ .crash) ∧
      (∀ i, path (i+1) = step apply journal owner width (path i) (plan i)) ∧
      Ready.Latches w (n-1) 0 (fun t => (path t).saved.cursor < (path t).target) ∧
      (∀ i, (Ready.queue w i).head? = some (n-1) ↔ plan i = .work) ∧
      (∀ i < due, (path i).saved.cursor < k) ∧
      (path due).saved = ⟨k, journal.foldl apply initial⟩ := by
  intro k due
  let w := Ready.waves n 0 due
  let path := prefixAt apply initial journal n width
  have finish : (due-0) % n = 0 := by simp [due, Nat.mul_mod_left]
  have turn := Ready.last_slot n 0 due pos finish
  have member : n-1 ∈ List.range n := List.mem_range.mpr (by omega)
  have need (t : Nat) : (path t).saved.cursor < k ↔ t < due := by
    change min k (t / n * width) < k ↔ t < endTick n width k
    have := timed n width k t pos enough
    omega
  have zero : (path 0).saved = ⟨0, initial⟩ := by simp [path, prefixAt]
  refine ⟨w, path, grants n width k, zero, rfl, ?_, ?_, ?_,
    fun i => execute apply initial journal owner n width i pos enough, ⟨?_, ?_⟩,
    ?_, fun i lt => (need i).mpr lt, ?_⟩
  · rw [Valid, zero]
    exact ⟨⟨Nat.zero_le _, rfl⟩, Nat.zero_le _, Nat.le_refl _⟩
  · intro i
    unfold w Ready.waves
    split <;> simp
  · intro i
    unfold grants
    split <;> simp
  · intro required
    simp [w, Ready.waves, (need 0).mp required, member]
  · intro t _ required head
    have todo := (need (t+1)).mp required
    have old := (need t).mpr (by omega)
    have last := ((turn t).mp (head.resolve_left (fun h => h old))).2.2
    rw [Nat.sub_zero] at last
    simp [w, Ready.waves, todo, last, member]
  · intro i
    rw [show w = Ready.waves n 0 due from rfl, turn]
    by_cases ready : i < due ∧ (i+1) % n = 0 <;>
      simp [grants, show endTick n width k = due from rfl, ready]
  · have all : journal.length ≤ due / n * width :=
      (timed n width _ due pos enough).mpr (Nat.le_refl _)
    simp [path, prefixAt, Nat.min_eq_left all, k]

end Multi.Pending
