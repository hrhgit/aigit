import AigitFormal.Multi.Coalesce

/-!
Protocol 3 on one ordered, healthy connection. Counting complete frames,
not objects, bytes or journal positions. Each accepted frame produces one
transport receipt. The client reader can send it before the sync loop has
taken the corresponding update from its local queue. A receipt is neither
an application commit nor an agent acknowledgement.
-/
namespace Multi.Pipe

structure Counts where
  sent : Nat := 0
  verified : Nat := 0
  acknowledged : Nat := 0
  consumed : Nat := 0
  deriving DecidableEq, Repr

inductive Action where
  | send | verify | receipt | consume
  deriving DecidableEq, Repr

def step (s : Counts) : Action → Counts
  | .send => if s.sent = s.acknowledged then {s with sent := s.sent+1} else s
  | .verify => if s.verified < s.sent then {s with verified := s.verified+1} else s
  | .receipt =>
    if s.acknowledged < s.verified then {s with acknowledged := s.acknowledged+1} else s
  | .consume => if s.consumed < s.verified then {s with consumed := s.consumed+1} else s

def Valid (s : Counts) : Prop :=
  s.consumed ≤ s.verified ∧ s.acknowledged ≤ s.verified ∧
    s.verified ≤ s.sent ∧ s.sent ≤ s.acknowledged+1

theorem preserves (s : Counts) (a : Action) (ok : Valid s) : Valid (step s a) := by
  cases a <;> simp only [step] <;> split <;> simp [Valid] at * <;> omega

theorem one_in_flight (xs : List Action) :
    let s := xs.foldl step {}
    s.sent - s.acknowledged ≤ 1 ∧
    s.sent - s.consumed = (s.sent - s.verified) + (s.verified - s.consumed) := by
  have ok (s : Counts) (h : Valid s) : Valid (xs.foldl step s) := by
    induction xs generalizing s with
    | nil => exact h
    | cons a _ ih => exact ih _ (preserves s a h)
  have good := ok {} (by simp [Valid])
  unfold Valid at good
  dsimp only
  omega

def burst : Nat → List Action
  | 0 => []
  | n+1 => burst n ++ [.send, .verify, .receipt]

theorem backlog (n : Nat) : (burst n).foldl step {} = ⟨n, n, n, 0⟩ := by
  induction n with
  | zero => rfl
  | succ n ih => simp [burst, List.foldl_append, ih, step]

theorem unbounded (limit : Nat) :
    ∃ xs : List Action, let s := xs.foldl step {}
      s.sent = s.acknowledged ∧ limit < s.verified - s.consumed := by
  exact ⟨burst (limit+1), by simp [backlog]⟩

/-- A finite arrival budget between drains does give a local bound. -/
theorem bounded (s : Counts) (xs : List Action) (drained : s.verified = s.consumed) :
    let t := xs.foldl step s
    t.verified - t.consumed ≤ xs.count .verify := by
  suffices ∀ a, let b := xs.foldl step a
      b.verified - b.consumed ≤ a.verified - a.consumed + xs.count .verify by
    simpa [drained] using this s
  clear drained
  induction xs with
  | nil => simp
  | cons a xs ih =>
    intro t
    have next := ih (step t a)
    dsimp only [List.foldl_cons]
    apply Nat.le_trans next
    cases a <;> simp only [step, List.count_cons] <;> split <;> simp <;> omega

/-- After checking a whole chain, retain only its endpoint for later
    computation, provided the complete immutable journal is still addressable.
    The proof compares effects, not only the last frame number. -/
theorem compact {S E : Type} (apply : S → E → S) (initial : S) (journal : List E)
    (owner : Nat) (s : Coalesce.Receiver S) (ok : Coalesce.Expected apply initial journal s)
    (frames : List Coalesce.Frame) :
    let t := frames.foldl (Coalesce.receive apply journal owner) s
    Coalesce.advance apply journal s t.cursor = t := by
  have chain (a : Coalesce.Receiver S) (h : Coalesce.Expected apply initial journal a) :
      let b := frames.foldl (Coalesce.receive apply journal owner) a
      Coalesce.Expected apply initial journal b ∧ a.cursor ≤ b.cursor := by
    induction frames generalizing a with
    | nil => exact ⟨h, Nat.le_refl _⟩
    | cons f _ ih =>
      obtain ⟨h', le⟩ := Coalesce.preserves apply initial journal owner a f h
      obtain ⟨final, after⟩ := ih _ h'
      exact ⟨final, Nat.le_trans le after⟩
  intro t
  obtain ⟨ht, le⟩ := chain s ok
  rw [Coalesce.prefix_effects apply initial journal s ok t.cursor le]
  have eq : t.result = (journal.take t.cursor).foldl apply initial := ht.2
  rw [← eq]

/-- Dropping frames before checking their bases is different. A continuous
    chain must not be inferred from just its endpoints. -/
theorem broken_chain :
    let frames : List Coalesce.Frame := [⟨0,0,1,true⟩, ⟨0,2,3,true⟩]
    let s := Coalesce.replay Nat.add 0 [1,2,3] 0 frames
    let shortcut := Coalesce.replay Nat.add 0 [1,2,3] 0 [⟨0,0,3,true⟩]
    s.cursor = 1 ∧ shortcut.cursor = 3 ∧ s.result ≠ shortcut.result := by decide

end Multi.Pipe
