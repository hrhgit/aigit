import AigitFormal.Multi.Latency
import AigitFormal.Multi.Transfer

/-!
A proposed single dispatcher. Queue *keys*, not the payloads or effects.
Each slot grants one bounded operation to the head. If more work remains
afterwards the key goes to the back. Membership is latched on transition to
ready, never by periodically reading every source. Arrivals at the same
instant may be ordered arbitrarily. Their payloads must be recoverable
separately (Coalesce.recoverable_iff).
-/
namespace Multi.Ready

abbrev Wakes := Nat → List Nat

def admit (waiting fresh : List Nat) := waiting ++ Transfer.missing waiting fresh

def queue (w : Wakes) : Nat → List Nat
  | 0 => admit [] (w 0)
  | t+1 => admit (queue w t).tail (w (t+1))

theorem admitted (waiting fresh : List Nat) (x : Nat) :
    x ∈ admit waiting fresh ↔ x ∈ waiting ∨ x ∈ fresh := by
  simp [admit, Transfer.required]
  grind

theorem unique (w : Wakes) (t : Nat) : (queue w t).Nodup := by
  have step (xs ys : List Nat) (nd : xs.Nodup) : (admit xs ys).Nodup := by
    refine List.nodup_append.mpr ⟨nd, Transfer.once _ _, ?_⟩
    intro x hx y hy eq
    exact (Transfer.required _ _ _ |>.mp hy).2 (eq ▸ hx)
  induction t with
  | zero => exact step _ _ (by simp)
  | succ t ih => exact step _ _ ih.tail

/-- The queue is bounded by the number of sources, even if each source
    has an unbounded number of messages or redundant wakeups. -/
theorem space (w : Wakes) (keys : List Nat) (bounded : ∀ i, w i ⊆ keys) (t : Nat) :
    (queue w t).length ≤ keys.length := by
  have sub : queue w t ⊆ keys := by
    induction t with
    | zero => simpa [queue, admit, List.subset_def, Transfer.required] using bounded 0
    | succ t ih =>
      intro x mem
      rcases (admitted _ _ x).mp mem with older | new
      · exact ih (List.mem_of_mem_tail older)
      · exact bounded _ new
  simpa only [Transfer.unit_cost] using Transfer.lower (fun _ => 1) _ _ (unique w t) sub

/-- New arrivals cannot get in front of any existing entry. The exact slot
    of a waiting key is fixed even if the arrival stream never stops. -/
theorem fifo (w : Wakes) (key t : Nat) (ahead behind : List Nat)
    (present : queue w t = ahead ++ key :: behind) :
    (queue w (t + ahead.length)).head? = some key := by
  induction ahead generalizing t behind with
  | nil => simp [present]
  | cons x xs ih =>
    have next : queue w (t+1) =
        xs ++ key :: (behind ++ Transfer.missing (queue w t).tail (w (t+1))) := by
      simp [queue, admit, present]
    simpa only [List.length_cons, show t + (xs.length + 1) = t + 1 + xs.length by omega] using
      ih (t+1) _ next

theorem wait_bound (w : Wakes) (keys : List Nat) (bounded : ∀ i, w i ⊆ keys)
    (key t : Nat) (mem : key ∈ queue w t) :
    ∃ u ≥ t, u < t + keys.length ∧ (queue w u).head? = some key := by
  obtain ⟨ahead, behind, place⟩ := List.append_of_mem mem
  have len := space w keys bounded t
  rw [place, List.length_append, List.length_cons] at len
  exact ⟨t + ahead.length, by omega, by omega, fifo w key t _ _ place⟩

/-- With one key per grant, no scheduler can guarantee a smaller worst
    case when all distinct sources are ready at the same time. -/
theorem minimum (keys served : List Nat) (nd : keys.Nodup) (all : keys ⊆ served) :
    keys.length ≤ served.length := by
  simpa only [Transfer.unit_cost] using Transfer.lower (fun _ => 1) _ _ nd all

/-- A wake is required only at entry to ready state or after taking the key
    from the queue with more work left. No refresh of a waiting key. -/
def Latches (w : Wakes) (key start : Nat) (ready : Nat → Prop) : Prop :=
  (ready start → key ∈ w start) ∧
  ∀ t ≥ start, ready (t+1) → (¬ready t ∨ (queue w t).head? = some key) → key ∈ w (t+1)

theorem stays (w : Wakes) (key start : Nat) (ready : Nat → Prop)
    (latched : Latches w key start ready) {t : Nat} (later : start ≤ t)
    (needed : ready t) : key ∈ queue w t := by
  induction later with
  | refl =>
    cases start <;> rw [queue, admitted] <;> exact .inr (latched.1 needed)
  | @step t h ih =>
    rw [queue, admitted]
    by_cases fresh : ¬ready t ∨ (queue w t).head? = some key
    · exact .inr (latched.2 t h needed fresh)
    have mem := ih (by grind)
    left
    cases eq : queue w t <;> simp [eq] at mem fresh ⊢ <;> grind

open Wake

def Required (init : State) (plan : Nat → Action) (t : Nat) :=
  NeedsService (trace init plan t)

/-- Input assumptions for one source in the shared dispatcher's queue. -/
structure Scheduled (w : Wakes) (keys : List Nat) (key start transit : Nat)
    (init : State) (plan : Nat → Action) : Prop where
  bounded : ∀ i, w i ⊆ keys
  valid : Valid init
  clean : Latency.Restored init
  stable : ∀ t ≥ start, plan t ≠ .disconnect
  link : ∀ t ≥ start, let s := trace init plan t
    s.pending = true → s.dirty = false → ∃ u ≥ t, u < t + transit ∧ plan u = .deliver
  latched : Latches w key start (Required init plan)
  take : ∀ i ≥ start, (queue w i).head? = some key → plan i = .serve

/-- Notifications still need their own delivery guarantee. Dispatcher
    service, however, follows from queue placement, not a fairness oracle. -/
theorem within {w : Wakes} {keys : List Nat} {key start transit : Nat}
    {init : State} {plan : Nat → Action} (ok : Scheduled w keys key start transit init plan) :
    Latency.Within init plan start keys.length transit := by
  intro i hi
  refine ⟨ok.stable i hi, ?_, ok.link i hi⟩
  intro work
  have mem := stays _ _ _ _ ok.latched hi work
  obtain ⟨u, after, due, head⟩ := wait_bound w keys ok.bounded key i mem
  exact ⟨u, after, due, ok.take u (by omega) head⟩

theorem deadline {w : Wakes} {keys : List Nat} {key start transit : Nat}
    {init : State} {plan : Nat → Action} (ok : Scheduled w keys key start transit init plan)
    (t : Nat) (online : start ≤ t) :
    (trace init plan t).revision ≤
      (trace init plan (t + max keys.length transit + 2 * keys.length)).applied :=
  Latency.deadline ok.valid ok.clean (within ok) t online

/-- Keeping the newly arrived key at the front instead of the back can
    leave a second, continuously ready source waiting forever. -/
def priority : Nat → List Nat
  | 0 => [0, 1]
  | t+1 => 0 :: (priority t).tail

theorem starvation (t : Nat) :
    1 ∈ priority t ∧ (priority t).head? = some 0 ∧
    (queue (fun n => if n = 0 then [0,1] else [0]) 1).head? = some 1 := by
  have same : priority t = [0,1] := by
    induction t with
    | zero => rfl
    | succ n ih => rw [priority, ih]; rfl
  rw [same]
  decide

end Multi.Ready
