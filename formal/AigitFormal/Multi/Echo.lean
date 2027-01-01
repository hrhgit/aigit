import Std

/-!
One live reference on a single ordered subscription, after batch and object
validation. The peer's previous value must be checked against the stream,
not against the latest local push receipt. Model the matching-echo branch
of Stream.observe, where several consecutive pushed tips can be skipped.
Foreign updates still need tracking_matches under the round lock.
-/
namespace Multi.Echo

structure State where
  tip : Nat
  pushed : List Nat
  deriving DecidableEq, Repr

def visible (s : State) := s.pushed.getLast?.getD s.tip

/-- Drop through the first match, or clear the list on an external tip. -/
def remaining (new : Nat) : List Nat → List Nat
  | [] => []
  | x :: xs => if x = new then xs else remaining new xs

def receive (s : State) (old new : Nat) : Option State :=
  if old = s.tip then some ⟨new, remaining new s.pushed⟩ else none

theorem mismatch (s : State) (old new : Nat) (wrong : old ≠ s.tip) :
    receive s old new = none := by simp [receive, wrong]

theorem retire (tip new : Nat) (before after : List Nat) (first : new ∉ before) :
    receive ⟨tip, before ++ new :: after⟩ tip new = some ⟨new, after⟩ := by
  have eq : remaining new (before ++ new :: after) = after := by
    induction before with
    | nil => simp [remaining]
    | cons x xs ih =>
      simp at first
      simp [remaining, Ne.symm first.1, ih first.2]
  simp [receive, eq]

theorem unchanged (s t : State) (old new : Nat) (echo : new ∈ s.pushed)
    (ok : receive s old new = some t) :
    t.tip = new ∧ visible t = visible s := by
  unfold receive at ok
  split at ok <;> simp at ok
  subst t
  rename_i joined
  clear joined
  refine ⟨rfl, ?_⟩
  unfold visible
  cases s with
  | mk tip pushed =>
    dsimp only at echo ⊢
    induction pushed with
    | nil => contradiction
    | cons x xs ih =>
      by_cases matchHead : x = new
      · subst x
        cases xs with
        | nil => simp [remaining]
        | cons y ys => simp [remaining, List.getLast?_eq_some_getLast]
      · have tail := ih ((List.mem_cons.mp echo).resolve_left (Ne.symm matchHead))
        cases xs with
        | nil => simp_all
        | cons y ys => simpa [remaining, matchHead] using tail

/-- Any matching batch retires at least one pending tip, including an
    external update which clears the pending list for reconciliation. -/
theorem progress (s t : State) (old new : Nat) (ok : receive s old new = some t)
    (work : s.pushed ≠ []) : t.pushed.length < s.pushed.length := by
  unfold receive at ok
  split at ok <;> simp at ok
  subst t
  suffices ∀ xs : List Nat, xs ≠ [] → (remaining new xs).length < xs.length from
    this _ work
  intro xs
  induction xs with
  | nil => simp
  | cons x xs ih =>
    intro _
    by_cases eq : x = new
    · simp [remaining, eq]
    · simp only [remaining, ite_eq_right eq, List.length_cons]
      cases xs with
      | nil => simp [remaining]
      | cons y ys => exact Nat.lt_succ_of_lt (ih (by simp))

inductive Echoes : State → State → Prop
  | nil (s) : Echoes s s
  | next {s t u old new} (echo : new ∈ s.pushed) (ok : receive s old new = some t)
      (rest : Echoes t u) : Echoes s u

theorem stays_latest {s t : State} (events : Echoes s t) : visible t = visible s := by
  induction events with
  | nil => rfl
  | next echo ok _ ih => exact ih.trans (unchanged _ _ _ _ echo ok).2

theorem delayed :
    let s : State := ⟨10, [11,12]⟩
    let between : State := ⟨11, [12]⟩
    receive s 10 11 = some between ∧ visible between = 12 ∧
      receive between 11 12 = receive s 10 12 ∧ receive between 12 13 = none := by decide

end Multi.Echo
