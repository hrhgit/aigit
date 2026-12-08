import AigitFormal.QueueV2.Model

/-!
# Labeled `QueueV2` traces for checking the real kernel against the model

`QueueV2.world` operates on anonymous entries `E`. Here each active entry carries a unique id
(`Nat`), and `LState` also tracks every observable outcome (landed, rejected by hook, rejected
after `MAX` main moves, canceled, final `attempts`, alarms raised, kernel `reask`s and `waiting`
events).

`arriveL_erase`, `tickL_erase`, `askL_erase`, `stepL_erase` and `stepL_world` prove that
erasing ids and history yields the proven `QueueV2.Model` transitions.
-/

namespace QueueV2

/-- State of the labeled queue. -/
structure LState where
  q             : List (Nat × E) := []
  landed        : List Nat := []
  rejectedHook  : List Nat := []
  rejectedMoved : List Nat := []
  canceled      : List Nat := []
  /-- Final `attempts` recorded for every entry that has left the queue. -/
  doneAttempts  : List (Nat × Nat) := []
  /-- Every id that has ever raised a `queue_alarm` (at most once each). -/
  alarmed       : List Nat := []
  /-- Cumulative ids put back in line by the kernel fallback (`reask: true`). -/
  reasked       : List Nat := []
  /-- Cumulative ids answered `pending` (`waiting` events). -/
  waited        : List Nat := []
deriving Repr

/-- Erase ids and history to obtain the bare model's queue `List E`. -/
def LState.erase (s : LState) : List E := s.q.map Prod.snd

/-- External inputs for one step, naming entries by id. -/
structure StepAct where
  cancels  : List Nat := []
  retries  : List Nat := []
  replaces : List Nat := []
  arrivals : Nat := 0
  ans      : Ans := .allow
  moved    : Bool := false
deriving Repr

/-- Cancel entries whose ids are in `ids`. -/
def cancelL (ids : List Nat) (s : LState) : LState :=
  let removed := s.q.filter (fun p => ids.contains p.1)
  let kept    := s.q.filter (fun p => !ids.contains p.1)
  { s with
    q            := kept
    canceled     := s.canceled ++ removed.map Prod.fst
    doneAttempts := s.doneAttempts ++ removed.map (fun p => (p.1, p.2.a)) }

/-- Apply outside retries and in-place replacements to one labeled entry. -/
def adjEntry (retries replaces : List Nat) (p : Nat × E) : Nat × E :=
  (p.1, replaced (replaces.contains p.1) (retried (retries.contains p.1) p.2))

/-- Apply outside retries and in-place replacements across the queue. -/
def adjL (retries replaces : List Nat) (s : LState) : LState :=
  { s with q := s.q.map (adjEntry retries replaces) }

/-- A freshly enqueued entry. -/
def freshEntry : E := ⟨false, 0, 0, 0, 0, 0⟩

/-- `n` newly arrived labeled entries starting at `fresh`. -/
def freshEntries : Nat → Nat → List (Nat × E)
  | _, 0 => []
  | fresh, n + 1 => (fresh, freshEntry) :: freshEntries (fresh + 1) n

/-- Append `n` newly arrived entries to the back of the queue. -/
def arriveL (fresh n : Nat) (s : LState) : LState × Nat :=
  ({ s with q := s.q ++ freshEntries fresh n }, fresh + n)

/-- One tick passes: every entry ages, alarms fire once at `T`, and waiting entries
count down towards `reask` (`t : 1 → 0` emits a `reask`). -/
def tickL (c : Cfg) (s : LState) : LState :=
  let newAlarms := s.q.filterMap (fun p =>
    let e' := tk c p.2
    if p.2.al == 0 && decide (0 < e'.al) then some p.1 else none)
  let newReasks := s.q.filterMap (fun p =>
    if c.reask && p.2.t == 1 then some p.1 else none)
  { s with
    q       := s.q.map (fun p => (p.1, tk c p.2))
    alarmed := s.alarmed ++ newAlarms
    reasked := s.reasked ++ newReasks }

/-- Result of asking about the first queued entry in a labeled queue. -/
structure AskRes where
  q             : List (Nat × E)
  landed        : List Nat := []
  rejectedHook  : List Nat := []
  rejectedMoved : List Nat := []
  doneAttempts  : List (Nat × Nat) := []
  waited        : List Nat := []

/-- Ask about the first queued (`t = 0`) entry, recording what happened to its id. -/
def askQ (c : Cfg) (ans : Ans) (moved : Bool) : List (Nat × E) → AskRes
  | [] => { q := [] }
  | (id, e) :: es =>
    if e.t = 0 then
      match ans with
      | .deny =>
        { q := es, rejectedHook := [id], doneAttempts := [(id, e.a + 1)] }
      | .allow =>
        if moved then
          if c.MAX ≤ e.a + 1 then
            { q := es, rejectedMoved := [id], doneAttempts := [(id, e.a + 1)] }
          else
            { q := (id, { e with a := e.a + 1 }) :: es }
        else
          { q := es, landed := [id], doneAttempts := [(id, e.a + 1)] }
      | .pending =>
        { q := (id, { e with p := e.p + 1, a := e.a + 1, t := c.R + 1 }) :: es, waited := [id] }
    else
      let r := askQ c ans moved es
      { r with q := (id, e) :: r.q }

/-- One ask on `LState`. -/
def askL (c : Cfg) (ans : Ans) (moved : Bool) (s : LState) : LState :=
  let r := askQ c ans moved s.q
  { s with
    q             := r.q
    landed        := s.landed ++ r.landed
    rejectedHook  := s.rejectedHook ++ r.rejectedHook
    rejectedMoved := s.rejectedMoved ++ r.rejectedMoved
    doneAttempts  := s.doneAttempts ++ r.doneAttempts
    waited        := s.waited ++ r.waited }

/-- One full step of the labeled queue, mirroring `QueueV2.world`:
cancels, retries and replacements, arrivals, tick (alarm + reask), then one ask. -/
def stepL (c : Cfg) (act : StepAct) (s : LState) (fresh : Nat) : LState × Nat :=
  let s1 := cancelL act.cancels s
  let s2 := adjL act.retries act.replaces s1
  let (s3, fresh') := arriveL fresh act.arrivals s2
  let s4 := tickL c s3
  let s5 := askL c act.ans act.moved s4
  (s5, fresh')

/-! ## Erasure theorems -/

theorem freshEntries_erase : ∀ fresh n,
    (freshEntries fresh n).map Prod.snd = List.replicate n freshEntry
  | _, 0 => rfl
  | fresh, n + 1 => by simp [freshEntries, freshEntries_erase (fresh + 1) n, List.replicate_succ]

theorem arriveL_erase (fresh n : Nat) (s : LState) :
    (arriveL fresh n s).1.erase = s.erase ++ List.replicate n freshEntry := by
  simp [arriveL, LState.erase, freshEntries_erase]

theorem tickL_erase (c : Cfg) (s : LState) :
    (tickL c s).erase = tick c s.erase := by
  simp [tickL, LState.erase, tick, List.map_map, Function.comp_def]

theorem askQ_erase (c : Cfg) (ans : Ans) (moved : Bool) :
    ∀ q : List (Nat × E), (askQ c ans moved q).q.map Prod.snd = ask c ans moved (q.map Prod.snd)
  | [] => rfl
  | (id, e) :: es => by
    simp only [askQ, List.map_cons, ask]
    split
    · cases ans with
      | deny => simp [outcome]
      | allow =>
        cases moved with
        | false => simp [outcome]
        | true =>
          by_cases hM : c.MAX ≤ e.a + 1 <;> simp [outcome, hM]
      | pending => simp [outcome]
    · simp [askQ_erase c ans moved es]

theorem askL_erase (c : Cfg) (ans : Ans) (moved : Bool) (s : LState) :
    (askL c ans moved s).erase = ask c ans moved s.erase :=
  askQ_erase c ans moved s.q

/-- Unconditional erasure of `stepL`: tick, arrival and ask match `QueueV2.Model` exactly. -/
theorem stepL_erase (c : Cfg) (act : StepAct) (s : LState) (fresh : Nat) :
    (stepL c act s fresh).1.erase =
      ask c act.ans act.moved
        (tick c ((adjL act.retries act.replaces (cancelL act.cancels s)).erase ++
          List.replicate act.arrivals freshEntry)) := by
  simp [stepL, askL_erase, tickL_erase, arriveL_erase]

/-- Lookup predicate on `E` induced by a set of ids in `q`. -/
def hasByE (ids : List Nat) (q : List (Nat × E)) (e : E) : Bool :=
  q.any (fun p => decide (p.2 = e) && ids.contains p.1)

/-- Build a `QueueV2.Env` for step 0 matching `act` on `q`. -/
def StepAct.toEnv (act : StepAct) (q : List (Nat × E)) : Env where
  ans      := fun _ => act.ans
  moved    := fun _ => act.moved
  cancel   := fun _ => hasByE act.cancels q
  retry    := fun _ => hasByE act.retries q
  replace  := fun _ => hasByE act.replaces q
  arrivals := fun _ => List.replicate act.arrivals freshEntry

/-- `ids` treats entries with the same `E` uniformly on `q`. -/
def Uniform (ids : List Nat) (q : List (Nat × E)) : Prop :=
  ∀ p ∈ q, ∀ p' ∈ q, p.2 = p'.2 → ids.contains p.1 = ids.contains p'.1

theorem hasByE_eq (ids : List Nat) (q : List (Nat × E)) (hu : Uniform ids q)
    {p : Nat × E} (hp : p ∈ q) :
    hasByE ids q p.2 = ids.contains p.1 := by
  cases h : ids.contains p.1
  · cases h2 : hasByE ids q p.2
    · rfl
    · obtain ⟨p', hp', hcond⟩ := List.any_eq_true.1 h2
      simp only [Bool.and_eq_true, decide_eq_true_eq] at hcond
      have := hu p hp p' hp' hcond.1.symm
      rw [h, hcond.2] at this
      cases this
  · exact List.any_eq_true.2 ⟨p, hp, by simp only [decide_true, Bool.true_and, h]⟩

theorem filter_erase_eq (ids : List Nat) (q0 : List (Nat × E)) (hu : Uniform ids q0) :
    ∀ q : List (Nat × E), (∀ p ∈ q, p ∈ q0) →
      (q.filter (fun p => !ids.contains p.1)).map Prod.snd =
        (q.map Prod.snd).filter (fun e => !hasByE ids q0 e)
  | [], _ => rfl
  | p :: ps, hsub => by
    have hp : p ∈ q0 := hsub p (List.mem_cons_self ..)
    have hps : ∀ x ∈ ps, x ∈ q0 := fun x hx => hsub x (List.mem_cons_of_mem _ hx)
    have heq := hasByE_eq ids q0 hu hp
    simp only [List.filter_cons, List.map_cons, heq]
    cases ids.contains p.1
    · simp only [Bool.not_false, ite_true, List.map_cons, filter_erase_eq ids q0 hu ps hps]
    · simp only [Bool.not_true, Bool.false_eq_true, ite_false, filter_erase_eq ids q0 hu ps hps]

theorem adj_erase_eq (retries replaces : List Nat) (q0 : List (Nat × E))
    (hr : Uniform retries q0) (hp : Uniform replaces q0) :
    ∀ q : List (Nat × E), (∀ p ∈ q, p ∈ q0) →
      (q.map (adjEntry retries replaces)).map Prod.snd =
        (q.map Prod.snd).map (fun e => replaced (hasByE replaces q0 e) (retried (hasByE retries q0 e) e))
  | [], _ => rfl
  | x :: xs, hsub => by
    have hx : x ∈ q0 := hsub x (List.mem_cons_self ..)
    have hxs : ∀ y ∈ xs, y ∈ q0 := fun y hy => hsub y (List.mem_cons_of_mem _ hy)
    simp [adjEntry, hasByE_eq retries q0 hr hx, hasByE_eq replaces q0 hp hx,
      adj_erase_eq retries replaces q0 hr hp xs hxs]

/-- When `act` acts uniformly on entries with equal bare state `E` (in particular whenever
all entries in `s.q` have distinct `E`), erasing `stepL` is literally `QueueV2.world`. -/
theorem stepL_world (c : Cfg) (act : StepAct) (s : LState) (fresh : Nat)
    (hc : Uniform act.cancels s.q) (hr : Uniform act.retries s.q) (hp : Uniform act.replaces s.q) :
    (stepL c act s fresh).1.erase = world c (act.toEnv s.q) 0 s.erase := by
  rw [stepL_erase]
  unfold world StepAct.toEnv adj
  dsimp only
  congr 2
  have hsub : ∀ p ∈ (cancelL act.cancels s).q, p ∈ s.q := fun p hp =>
    (List.mem_filter.1 hp).1
  have hadj := adj_erase_eq act.retries act.replaces s.q hr hp (cancelL act.cancels s).q hsub
  have hfilt := filter_erase_eq act.cancels s.q hc s.q (fun _ h => h)
  simp only [adjL, cancelL, LState.erase] at hadj ⊢
  rw [hadj, hfilt]

end QueueV2
