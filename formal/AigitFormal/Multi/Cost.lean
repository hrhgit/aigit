import AigitFormal.Multi.Wake
import AigitFormal.Multi.Poll
import AigitFormal.Multi.Windows
import AigitFormal.Multi.Transfer

/-!
Count discovery, batch starts, and immutable objects in the models in which
they were defined. Periodic discovery and sending may be independently
optimized only when the release windows and the necessary objects are fixed
independently of the query schedule. No claim about Git's compression, OS
thread scheduling, or the absolute CPU cost of an operation.
-/
namespace Multi.Cost
open Wake

/-- One outstanding read credit suffices, even with a signal in flight. -/
def credit (s : State) : Nat :=
  if !s.subscribed || s.pending || s.dirty then 1 else 0

def triggers (xs : List Action) : Nat := xs.count .publish + xs.count .disconnect

theorem accounting (s : State) (xs : List Action) :
    queries s xs + credit (run s xs) ≤ credit s + triggers xs := by
  induction xs generalizing s with
  | nil => simp [queries, triggers, run]
  | cons a xs ih =>
    have tail := ih (step s a)
    have one : queries s [a] + credit (step s a) ≤ credit s + triggers [a] := by
      cases a <;> simp [queries, credit, triggers, step, serve] <;> grind
    change queries s (a :: xs) + credit (run (step s a) xs) ≤ _
    simp only [queries, triggers, List.count_cons, List.count_nil] at *
    omega

/-- The credit bound is attained when consecutive changes arrive just
    after the previous read and apply. Disconnections need not occur. -/
def separated : Nat → List Action
  | 0 => []
  | n+1 => [.publish, .deliver, .serve, .serve] ++ separated n

theorem tight (n v : Nat) :
    queries (idleAt v) (separated n) = n ∧ triggers (separated n) = n ∧
      run (idleAt v) (separated n) = idleAt (v + n) := by
  induction n generalizing v with
  | zero => simp [separated, run, queries, triggers]
  | succ n ih =>
    obtain ⟨count, total, final⟩ := ih (v+1)
    have next : run (idleAt v) [.publish, .deliver, .serve, .serve] = idleAt (v+1) := by
      simp [run, idleAt, step, serve]
    simp only [separated, run, List.foldl_append]
    unfold run at next final
    rw [next, final]
    simp [queries, idleAt, step, serve, triggers] at count total ⊢
    omega

/-- With a fixed post-read delay L, only D - L ticks remain for discovery.
    A new publication may be invisible until just after a scheduled read. -/
def Timely (q : Nat → Nat) (d lag : Nat) : Prop :=
  ∀ t, ∃ i, t < q i ∧ q i + lag ≤ t + d

theorem residual (q : Nat → Nat) (d lag : Nat) :
    Timely q d lag ↔ lag < d ∧ Poll.Discovers q (d - lag) := by
  constructor
  · intro ok
    obtain ⟨i, pos, bound⟩ := ok 0
    refine ⟨by omega, fun t => ?_⟩
    obtain ⟨j, lt, le⟩ := ok t
    exact ⟨j, lt, by omega⟩
  · rintro ⟨lt, read⟩ t
    obtain ⟨i, later, bound⟩ := read t
    exact ⟨i, later, by omega⟩

structure Work where
  duration : Nat
  deadline : Nat
  lag : Nat
  windows : List Windows.Window
  known : Transfer.Objects
  need : Transfer.Objects

structure Plan where
  query : Nat → Nat
  reads : Nat
  times : List Nat
  objects : Transfer.Objects

def Feasible (w : Work) (p : Plan) : Prop :=
  Poll.Ordered p.query ∧ Timely p.query w.deadline w.lag ∧
  p.query p.reads ≤ w.duration ∧ w.duration < p.query (p.reads + 1) ∧
  Windows.Covers w.windows p.times ∧ Transfer.Covers w.known w.need p.objects

def best (w : Work) : Plan :=
  let d := w.deadline - w.lag
  ⟨Poll.periodic d, w.duration / d, Windows.plan w.windows, Transfer.missing w.known w.need⟩

theorem feasible_iff (w : Work) :
    (∃ p, Feasible w p) ↔ w.lag < w.deadline := by
  constructor
  · rintro ⟨p, _, ok, _⟩
    exact ((residual _ _ _).mp ok).1
  · intro enough
    have pos : 0 < w.deadline - w.lag := by omega
    have read := Poll.periodic_optimal _ pos
    have count := Poll.minimum_count _ w.duration pos
    exact ⟨best w, read.1, (residual _ _ _).mpr ⟨enough, read.2.1⟩, count.2.1, count.2.2,
      Windows.feasible _, Transfer.sufficient _ _⟩

def bill (read start : Nat) (object : Nat → Nat) (p : Plan) :=
  p.reads * read + p.times.length * start + Transfer.cost object p.objects

/-- The same plan attains the lower bound for every choice of nonnegative
    additive prices. Real contention can only invalidate the independence
    assumption. It is not included in the theorem. -/
theorem optimum (w : Work) (p : Plan) (ok : Feasible w p) :
    Feasible w (best w) ∧
      ∀ read start weight, bill read start weight (best w) ≤ bill read start weight p := by
  obtain ⟨ordered, timely, _, last, times, objects⟩ := ok
  obtain ⟨enough, query⟩ := (residual _ _ _).mp timely
  have pos : 0 < w.deadline - w.lag := by omega
  have count := Poll.minimum_count _ w.duration pos
  have reads : (best w).reads ≤ p.reads := by
    apply Nat.le_of_not_gt
    intro excess
    exact Nat.not_le_of_gt last (Nat.le_trans (Poll.monotone _ ordered excess)
      (count.1 _ ordered query))
  have regular := Poll.periodic_optimal _ pos
  refine ⟨⟨regular.1, (residual _ _ _).mpr ⟨enough, regular.2.1⟩, count.2.1,
    count.2.2, Windows.feasible _, Transfer.sufficient _ _⟩, fun read start weight => ?_⟩
  exact Nat.add_le_add (Nat.add_le_add (Nat.mul_le_mul_right _ reads)
    (Nat.mul_le_mul_right _ (Windows.optimal _ _ times))) ((Transfer.minimum _ _ _ objects).2 weight)

/-- The notification mechanism must itself fit into the eliminated cost. -/
theorem saves (base watched reads perRead : Nat) :
    base + watched < base + reads * perRead ↔ watched < reads * perRead := by omega

/-- Retaining distinct obligations, each of positive size and impossible
    to discard or reconstruct, has no uniform storage limit. -/
theorem no_fixed_retention (limit : Nat) :
    ∃ obligations : Transfer.Objects, ∀ stored,
      Transfer.Covers [] obligations stored → limit < stored.length := by
  refine ⟨List.range (limit+1), fun stored ok => ?_⟩
  have sub : List.range (limit+1) ⊆ stored := fun x hx => (ok x hx).resolve_left (by simp)
  change limit + 1 ≤ stored.length
  simpa only [Transfer.unit_cost, List.length_range] using
    Transfer.lower (fun _ => 1) _ _ List.nodup_range sub

end Multi.Cost
