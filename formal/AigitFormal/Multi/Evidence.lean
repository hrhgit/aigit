import AigitFormal.Multi.Coalesce

/-!
One logical job with a fresh generation on replacement or takeover.
All executors consult the same durable authority. In the stronger protocol
the receiver commits an effect and its ID together. The effect list is an
audit (duplicates would be observable), not a set. The caller learns about
an effect *only* from positive evidence for that particular key.
-/
namespace Multi.Evidence

structure Key where
  site : Nat
  generation : Nat
  deriving DecidableEq, Repr

structure State where
  current : Key
  effects : List Key := []
  confirmed : Bool := false
  deriving DecidableEq, Repr

inductive Action where
  | execute (k : Key)
  | receipt (k : Key)
  | replace (site : Nat)
  | interrupt
  deriving DecidableEq, Repr

def step (s : State) : Action → State
  | .execute k =>
      if k = s.current ∧ k ∉ s.effects then { s with effects := k :: s.effects } else s
  | .receipt k =>
      if k = s.current ∧ k ∈ s.effects then { s with confirmed := true } else s
  | .replace site => ⟨⟨site, s.current.generation + 1⟩, s.effects, false⟩
  | .interrupt => s

def run (s : State) (xs : List Action) := xs.foldl step s

def Valid (s : State) : Prop :=
  s.effects.Nodup ∧ (s.confirmed = true → s.current ∈ s.effects) ∧
    ∀ k ∈ s.effects, k.generation ≤ s.current.generation

theorem preserves (s : State) (a : Action) (ok : Valid s) :
    Valid (step s a) ∧ s.current.generation ≤ (step s a).current.generation ∧
      s.effects ⊆ (step s a).effects := by
  rcases ok with ⟨unique, seen, bound⟩
  cases a <;> simp only [step] <;> try split
  all_goals simp [Valid, List.subset_def] <;> grind

theorem audit (s : State) (xs : List Action) (ok : Valid s) :
    Valid (run s xs) ∧ s.current.generation ≤ (run s xs).current.generation ∧
      s.effects ⊆ (run s xs).effects := by
  induction xs generalizing s with
  | nil => exact ⟨ok, Nat.le_refl _, List.Subset.refl _⟩
  | cons a _ ih =>
    obtain ⟨valid, gen, sub⟩ := preserves s a ok
    obtain ⟨valid', gen', sub'⟩ := ih _ valid
    exact ⟨valid', Nat.le_trans gen gen', List.Subset.trans sub sub'⟩

theorem from_empty (k : Key) (xs : List Action) :
    Valid (run { current := k } xs) :=
  (audit _ _ (by simp [Valid])).1

private theorem once {k : Key} {xs : List Key} (unique : xs.Nodup) (mem : k ∈ xs) :
    xs.count k = 1 := by
  induction xs with
  | nil => contradiction
  | cons a xs ih =>
    obtain ⟨fresh, tail⟩ := List.nodup_cons.mp unique
    rcases List.mem_cons.mp mem with rfl | found
    · simp [List.count_eq_zero_of_not_mem fresh]
    · have diff : a ≠ k := fun eq => fresh (eq ▸ found)
      simp [diff, ih tail found]

/-- An interruption immediately before or after the receiver commit can
    leave the caller in doubt. On either side of the gap, retrying the same
    key followed by successful lookup resolves it with exactly one effect. -/
theorem resolve (s : State) (ok : Valid s) :
    let k := s.current
    let retry := run s [.execute k, .receipt k]
    retry.confirmed = true ∧ retry.effects.count k = 1 ∧
      step retry (.execute k) = retry ∧ step retry (.receipt k) = retry := by
  by_cases done : s.current ∈ s.effects
  · simp [run, step, done, once ok.1 done]
  · simp [run, step, done, List.count_eq_zero_of_not_mem done]

theorem uncertain (k : Key) :
    let s : State := { current := k }
    let before := step s .interrupt
    let after := run s [.execute k, .interrupt]
    before.confirmed = false ∧ after.confirmed = false ∧
      before.effects.count k = 0 ∧ after.effects.count k = 1 ∧
      step before (.receipt k) = before ∧ (step after (.receipt k)).confirmed = true := by
  simp [run, step]

/-- An old execution cannot cross a change of authority even after a move
    back to the original site. Retain earlier effects for reconciliation. -/
theorem retired (s : State) (site : Nat) (xs : List Action) (ok : Valid s) :
    let next := run (step s (.replace site)) xs
    step next (.execute s.current) = next ∧ step next (.receipt s.current) = next ∧
      s.effects ⊆ next.effects := by
  intro next
  have h := audit _ xs (preserves _ (.replace site) ok).1
  have lt : s.current.generation < next.current.generation := h.2.1
  have diff : s.current ≠ next.current := fun eq =>
    Nat.ne_of_lt lt (congrArg Key.generation eq)
  exact ⟨by simp [step, diff], by simp [step, diff], h.2.2⟩

theorem coalesced (k : Key) (events : List Action) (owner : Nat)
    (frames : List Coalesce.Frame) :
    let s := (Coalesce.replay step { current := k } events owner frames).result
    Valid s ∧ (s.confirmed = true → s.effects.count s.current = 1) := by
  dsimp only
  rw [(Coalesce.agrees step { current := k } events owner frames).2]
  have ok := from_empty k (events.take (Coalesce.replay step {current := k} events owner frames).cursor)
  exact ⟨ok, fun yes => once ok.1 (ok.2.1 yes)⟩

end Multi.Evidence
