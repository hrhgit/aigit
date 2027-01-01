import AigitFormal.Multi.Poll

/-!
If notifications can silently vanish, consider two executions with no
notifications and the same clock and local inputs. A strategy may adapt
every decision to the time and its entire read history. A missing signal
is not evidence that nothing changed. A change just after tick t persists.
-/
namespace Multi.Recheck

abbrev Log := List (Nat × Bool)
abbrev Policy := Nat → Log → Bool

def log (p : Policy) (world : Option Nat) : Nat → Log
  | 0 => []
  | n+1 =>
    let prev := log p world n
    if p (n+1) prev then (n+1, Poll.answers world (n+1)) :: prev else prev

def Reliable (p : Policy) (d : Nat) : Prop :=
  ∃ report : Nat → Log → Bool, (∀ n, report n (log p none n) = false) ∧
    ∀ t n, t + d ≤ n → report n (log p (some t) n) = true

def reads (p : Policy) (n : Nat) := (log p none n).length

theorem monotone (p : Policy) {i j : Nat} (le : i ≤ j) : reads p i ≤ reads p j := by
  induction le with
  | refl => exact Nat.le_refl _
  | @step j _ ih =>
    apply Nat.le_trans ih
    simp only [reads, log]
    split <;> simp

/-- A strategy that performs no quiet read after t cannot even tell the
    difference, including when its next decision depends on past answers. -/
theorem identical (p : Policy) (t n : Nat) (no : reads p n ≤ reads p t) :
    log p (some t) n = log p none n := by
  induction n with
  | zero => rfl
  | succ n ih =>
    simp only [log, ih (Nat.le_trans (monotone p (Nat.le_succ n)) no)]
    by_cases due : p (n+1) (log p none n) = true
    · have early : n+1 ≤ t := by
        apply Decidable.byContradiction
        intro late
        have prior := monotone p (show t ≤ n by omega)
        simp only [reads, log, due, ↓reduceIte, List.length_cons] at no
        unfold reads at prior
        omega
      simp [Poll.answers, Nat.not_lt_of_ge early]
    · simp [due]

theorem necessary (p : Policy) (d : Nat) (yes : Reliable p d) (t : Nat) :
    reads p t < reads p (t+d) := by
  obtain ⟨report, quiet, noticed⟩ := yes
  apply Decidable.byContradiction
  intro h
  have yes := noticed t (t+d) (Nat.le_refl _)
  rw [identical p t _ (by omega), quiet] at yes
  contradiction

theorem lower (p : Policy) (d n : Nat) (yes : Reliable p d) :
    0 < d ∧ n / d ≤ reads p n := by
  have pos : 0 < d := by
    have more := necessary p d yes 0
    apply Decidable.byContradiction
    intro h
    simp [show d = 0 by omega] at more
  have blocks (k : Nat) : k ≤ reads p (k*d) := by
    induction k with
    | zero => omega
    | succ k ih =>
      rw [Nat.succ_mul]
      exact Nat.lt_of_le_of_lt ih (necessary p d yes _)
  exact ⟨pos, Nat.le_trans (blocks _) (monotone p (Nat.div_mul_le_self n d))⟩

def latest : Log → Nat
  | [] => 0
  | (n, _) :: _ => n

def changed : Log → Bool
  | [] => false
  | (_, answer) :: _ => answer

/-- Signals can advance a check. Restart the deadline at the actual read,
    so an early wake need not be followed by a redundant timer read. -/
def policy (d : Nat) (hint : Nat → Bool) : Policy :=
  fun n l => hint n || decide (latest l + d ≤ n)

theorem current (d : Nat) (pos : 0 < d) (hint : Nat → Bool) (world : Option Nat) (n : Nat) :
    let l := log (policy d hint) world n
    latest l ≤ n ∧ n < latest l + d ∧ changed l = Poll.answers world (latest l) := by
  induction n with
  | zero =>
    cases world <;> simp [log, latest, changed, Poll.answers, pos]
  | succ n ih =>
    by_cases no : policy d hint (n+1) (log (policy d hint) world n) = true
    · simp [log, no, latest, changed, pos]
    · simp only [log, ite_eq_right no]
      simp only [policy, Bool.or_eq_true, decide_eq_true_eq, not_or] at no
      exact ⟨Nat.le.step ih.1, Nat.lt_of_not_ge no.2, ih.2.2⟩

theorem sufficient (d : Nat) (pos : 0 < d) (hint : Nat → Bool) :
    Reliable (policy d hint) d := by
  refine ⟨fun _ l => changed l, fun n => (current d pos hint none n).2.2, ?_⟩
  intro t n due
  obtain ⟨_, recent, answer⟩ := current d pos hint (some t) n
  simp only [answer, Poll.answers, decide_eq_true_eq]
  omega

theorem early (d : Nat) (hint : Nat → Bool) (t n : Nat) (after : t < n)
    (signal : hint n = true) : changed (log (policy d hint) (some t) n) = true := by
  cases n with
  | zero => omega
  | succ n => simp [log, policy, signal, changed, Poll.answers, after]

theorem optimal (d n : Nat) (pos : 0 < d) :
    let quiet := policy d (fun _ => false)
    Reliable quiet d ∧ reads quiet n = n / d ∧
      ∀ p, Reliable p d → reads quiet n ≤ reads p n := by
  intro quiet
  have exact_time (k : Nat) : latest (log quiet none k) = reads quiet k * d := by
    induction k with
    | zero => simp [log, reads, latest]
    | succ k ih =>
      have recent : k < latest (log quiet none k) + d :=
        (current d pos (fun _ => false) none k).2.1
      simp only [reads, log]
      split
      · rename_i hit
        change policy d (fun _ => false) (k+1) (log quiet none k) = true at hit
        simp [policy] at hit
        simp only [latest, List.length_cons, Nat.succ_mul]
        unfold reads at ih
        omega
      · exact ih
  have good : Reliable quiet d := sufficient _ pos _
  have eq : reads quiet n = n / d :=
    Nat.le_antisymm ((Nat.le_div_iff_mul_le pos).mpr (by
      rw [← exact_time]
      exact (current d pos (fun _ => false) none n).1)) (lower quiet d n good).2
  exact ⟨good, eq, fun p safe => eq ▸ (lower p d n safe).2⟩

/-- Hints requiring immediate reads can include known deadlines. Compare
    against all adaptive schedules under the same external wake sequence. -/
def Responds (p : Policy) (hint : Nat → Bool) : Prop :=
  ∀ n, hint (n+1) = true → p (n+1) (log p none n) = true

private theorem last_read (p : Policy) (n : Nat) :
    let t := latest (log p none n)
    t ≤ n ∧ reads p t = reads p n := by
  induction n with
  | zero => exact ⟨Nat.le_refl _, rfl⟩
  | succ n ih =>
    by_cases read : p (n+1) (log p none n) = true
    · simp [log, read, latest]
    · have unchanged : log p none (n+1) = log p none n := by simp [log, read]
      simp only [reads, unchanged]
      exact ⟨Nat.le.step ih.1, ih.2⟩

theorem with_hints (d : Nat) (pos : 0 < d) (hint : Nat → Bool) :
    let wait := policy d hint
    Reliable wait d ∧ Responds wait hint ∧
      ∀ p, Reliable p d → Responds p hint → ∀ n, reads wait n ≤ reads p n := by
  intro wait
  refine ⟨sufficient _ pos _, fun n h => by simp [wait, policy, h], ?_⟩
  intro p good prompt n
  induction n using Nat.strongRecOn with
  | ind n ih =>
    cases n with
    | zero => exact Nat.le_refl _
    | succ k =>
      have previous := ih k (by omega)
      by_cases due : wait (k+1) (log wait none k) = true
      · have more : reads wait (k+1) = reads wait k + 1 := by simp [reads, log, due]
        rw [more]
        simp only [wait, policy, Bool.or_eq_true, decide_eq_true_eq] at due
        rcases due with wake | timer
        · have next : reads p (k+1) = reads p k + 1 := by simp [reads, log, prompt k wake]
          omega
        · let t := latest (log wait none k)
          obtain ⟨le, eq⟩ := last_read wait k
          have earlier : reads wait t ≤ reads p t := ih t (Nat.lt_succ_of_le le)
          have progress := necessary p d good t
          have enough : reads p (t+d) ≤ reads p (k+1) := monotone p timer
          exact Nat.lt_of_le_of_lt (eq ▸ earlier) (Nat.lt_of_lt_of_le progress enough)
      · have same : reads wait (k+1) = reads wait k := by simp [reads, log, due]
        rw [same]
        exact Nat.le_trans previous (monotone p (Nat.le_succ _))

end Multi.Recheck
