/-!
One observation round over disjoint accounting units. A unit can be a
subtree with a trustworthy total or a single tracked object. A vanished or
new unit has size zero on one side. A complete change record certifies the
stable units. The other sizes can vary independently, without an upper bound.
-/
namespace Cleanup.Accounting

abbrev Snapshot := Nat → Nat

def total (ids : List Nat) (bytes : Snapshot) := (ids.map bytes).sum

def Agrees (stable : List Nat) (old now : Snapshot) : Prop :=
  ∀ k ∈ stable, now k = old k

/-- Any terminating adaptive algorithm that observes one current size per
    query (or one richer observation). It can choose the next unit based on all answers so far. -/
inductive Query (α : Type) (β : Type := Nat) where
  | done (answer : α)
  | read (k : Nat) (next : β → Query α β)

variable {α β : Type}

def Query.run (now : Nat → β) : Query α β → α × List Nat
  | .done a => (a, [])
  | .read k next =>
    let tail := run now (next (now k))
    (tail.1, k :: tail.2)

def Exact (q : Query α) (stable dirty : List Nat) (old : Snapshot) (answer : Nat → α) : Prop :=
  ∀ now, Agrees stable old now → (q.run now).1 = answer (total (stable ++ dirty) now)

private def scan (acc : Nat) : List Nat → Query Nat
  | [] => .done acc
  | k :: ks => .read k fun bytes => scan (acc + bytes) ks

/-- Persist the previous total and old per-unit charges. Only the dirty
    charges need to be looked up, then remeasured from the live snapshot. -/
def refresh (previous : Nat) (old : Snapshot) (dirty : List Nat) :=
  scan (previous - total dirty old) dirty

private theorem scan_result (now : Snapshot) (acc : Nat) (ids : List Nat) :
    (scan acc ids).run now = (acc + total ids now, ids) := by
  induction ids generalizing acc with
  | nil => simp [scan, Query.run, total]
  | cons k ks ih => simp [scan, Query.run, ih, total, Nat.add_assoc]

theorem refresh_exact {stable : List Nat} {old now : Snapshot} (same : Agrees stable old now)
    (dirty : List Nat) :
    (refresh (total (stable ++ dirty) old) old dirty).run now =
      (total (stable ++ dirty) now, dirty) := by
  have eq : stable.map now = stable.map old := List.map_congr_left same
  simp [refresh, scan_result, total, eq]

/-- The sequence of future queries is unchanged too. -/
theorem indistinguishable (q : Query α β) {now other : Nat → β}
    (same : ∀ k ∈ (q.run now).2, now k = other k) : q.run now = q.run other := by
  induction q with
  | done => rfl
  | read k next ih =>
    rw [Query.run] at same ⊢
    have eq := same k (by simp)
    have tail := ih (now k) (fun i hi => same i (List.mem_cons_of_mem _ hi))
    rw [Query.run, ← eq, tail]

private def grow (now : Snapshot) (k extra : Nat) : Snapshot :=
  fun i => if i = k then now i + extra else now i

private theorem gain (now : Snapshot) (k extra : Nat) (ids : List Nat) :
    total ids now + (if k ∈ ids then extra else 0) ≤ total ids (grow now k extra) := by
  induction ids with
  | nil => simp [total]
  | cons i ids ih =>
    simp only [total, List.map_cons, List.sum_cons, List.mem_cons] at ih ⊢
    by_cases h : i = k
    · subst i
      rw [ite_eq_left (Or.inl rfl), show grow now k extra k = now k + extra by simp [grow]]
      omega
    · rw [show grow now k extra i = now i by simp [grow, h]]
      simp only [Ne.symm h, false_or]
      omega

/-- A decision that would change after a sufficiently large increase must
    inspect every uncertified unit on this input. Applies to early exits too. -/
theorem must_read {q : Query α} {stable dirty : List Nat} {old now : Snapshot} {answer : Nat → α}
    (correct : Exact q stable dirty old answer) (same : Agrees stable old now)
    (apart : ∀ k ∈ dirty, k ∉ stable) (extra : Nat)
    (different : ∀ n, total (stable ++ dirty) now + extra ≤ n →
      answer n ≠ answer (total (stable ++ dirty) now)) : dirty ⊆ (q.run now).2 := by
  intro k member
  by_cases read : k ∈ (q.run now).2
  · exact read
  · have agrees : Agrees stable old (grow now k extra) := by
      intro i hi
      have ne : i ≠ k := fun eq => apart k member (eq ▸ hi)
      simp [grow, ne, same i hi]
    have invisible : q.run now = q.run (grow now k extra) := by
      apply indistinguishable
      intro i hi
      have ne : i ≠ k := fun eq => read (eq ▸ hi)
      simp [grow, ne]
    have larger := gain now k extra (stable ++ dirty)
    rw [ite_eq_left (List.mem_append_right _ member)] at larger
    apply False.elim
    apply different _ larger
    rw [← correct _ agrees, ← correct _ same, invisible]

theorem least_reads {q : Query Nat} {stable dirty : List Nat} {old now : Snapshot}
    (correct : Exact q stable dirty old id) (same : Agrees stable old now)
    (apart : ∀ k ∈ dirty, k ∉ stable) (once : dirty.Nodup) :
    ((refresh (total (stable ++ dirty) old) old dirty).run now).2.length ≤ (q.run now).2.length := by
  rw [refresh_exact same]
  apply once.length_le_of_subset
  apply must_read correct same apart 1
  simp only [id]
  intros
  omega

/-- With no change evidence, even saying “within budget” needs full
    observation. A large partial sum can still prove an overrun early. -/
theorem within_requires_all {q : Query Bool} {ids : List Nat} {old now : Snapshot} {limit : Nat}
    (correct : Exact q [] ids old fun n => decide (n ≤ limit)) (fits : total ids now ≤ limit) :
    ids ⊆ (q.run now).2 := by
  apply must_read correct (by simp [Agrees]) (by simp) (limit + 1)
  intro n large
  have over : ¬ n ≤ limit := by omega
  simp [fits, over]

end Cleanup.Accounting
