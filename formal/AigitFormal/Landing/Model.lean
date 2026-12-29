import AigitFormal.Multi.Types

/-!
One change projected from the parsed batches of the first-parent walk.
Git supplies each landing commit once, with its immutable version. In a batch
the landing and the commit withdrawing it can arrive in either order. A revert
names a landing commit, even if its version has not been published locally.
See store/{trunk_step,history,history_diff}.rs and publish/records.rs.
-/

namespace Landing
open Multi (CommitId CloseReason)

structure Entry where
  commit : CommitId
  version : CommitId
  deriving DecidableEq, Repr

structure Batch where
  landings : List Entry := []
  reverts : List CommitId := []
  deriving Repr

structure Index where
  seen : List Entry := []
  live : List Entry := []
  deriving DecidableEq, Repr

/-- Incremental implementation. Keep the previous batch's live records until
    the whole incoming batch has been classified. -/
def advance (idx : Index) (b : Batch) : Index :=
  ⟨idx.seen ++ b.landings,
    (idx.live ++ b.landings).filter fun e => !b.reverts.contains e.commit⟩

/-- Independent specification. For each fresh landing, look forward through
    the suffix starting at its own batch. An earlier invalid target is inert. -/
def survives (history : List Batch) : Entry → Bool :=
  fun e => history.all fun b => !b.reverts.contains e.commit

def rebuild : List Batch → Index
  | [] => {}
  | b :: rest =>
    let later := rebuild rest
    ⟨b.landings ++ later.seen, b.landings.filter (survives (b :: rest)) ++ later.live⟩

theorem incremental (idx : Index) (history : List Batch) :
    history.foldl advance idx =
      ⟨idx.seen ++ (rebuild history).seen,
       idx.live.filter (survives history) ++ (rebuild history).live⟩ := by
  induction history generalizing idx with
  | nil =>
    have empty : idx.live.filter (survives []) = idx.live := List.filter_eq_self.mpr (by intros; rfl)
    simp [rebuild, empty]
  | cons b rest ih =>
    rw [List.foldl_cons, ih, rebuild]
    unfold survives
    simp [advance, List.filter_append, List.filter_filter, List.append_assoc, Bool.and_comm]

theorem rebuild_eq_fold (history : List Batch) :
    rebuild history = history.foldl advance {} := by
  rw [incremental]; simp

/-- Covers any cut at a trusted watermark, including a completely missing index. -/
theorem resume_from_prefix (before after : List Batch) :
    after.foldl advance (rebuild before) = rebuild (before ++ after) := by
  rw [rebuild_eq_fold, rebuild_eq_fold, List.foldl_append]

theorem live_iff (e : Entry) (idx : Index) (b : Batch) :
    e ∈ (advance idx b).live ↔
      (e ∈ idx.live ∨ e ∈ b.landings) ∧ e.commit ∉ b.reverts := by
  simp [advance, or_and_right]

theorem batch_order (idx : Index) (a b : Batch)
    (lands : a.landings.Perm b.landings) (undo : a.reverts.Perm b.reverts) (e : Entry) :
    e ∈ (advance idx a).live ↔ e ∈ (advance idx b).live := by
  rw [live_iff, live_iff, lands.mem_iff, undo.mem_iff]

/-- Two machines can land the same version with distinct commit IDs. -/
theorem same_version_survives (idx : Index) (left right : CommitId) (v : CommitId)
    (different : left ≠ right) (present : ⟨left, v⟩ ∈ idx.live) :
    let after := advance idx ⟨[⟨right, v⟩], [right]⟩
    ⟨left, v⟩ ∈ after.live ∧ ⟨right, v⟩ ∉ after.live := by
  simp [live_iff, present, different]

def lost (before after : Index) : Bool :=
  before.live.any fun e => !(after.live.map Entry.commit).contains e.commit

theorem loss_iff (idx : Index) (b : Batch) :
    lost idx (advance idx b) = true ↔ ∃ e ∈ idx.live, e.commit ∈ b.reverts := by
  simp only [lost, List.any_eq_true, Bool.not_eq_true', List.contains_eq_mem, decide_eq_false_iff_not]
  constructor
  · rintro ⟨e, old, gone⟩
    refine ⟨e, old, ?_⟩
    apply Classical.byContradiction
    intro keep
    exact gone (List.mem_map.mpr ⟨e, (live_iff ..).mpr ⟨.inl old, keep⟩, rfl⟩)
  · rintro ⟨e, old, target⟩
    refine ⟨e, old, ?_⟩
    intro mem
    obtain ⟨other, still, same⟩ := List.mem_map.mp mem
    exact ((live_iff ..).mp still).2 (same.symm ▸ target)

structure State where
  history : List Batch := []
  index : Index := {}
  known : List CommitId := []
  closed : Option CloseReason := none

def visible (s : State) : List Entry :=
  s.index.live.filter fun e => s.known.contains e.version

def accept (s : State) (b : Batch) : State :=
  let next := advance s.index b
  let reopen := s.closed == some .landed && lost s.index next
  { s with history := s.history ++ [b], index := next,
           closed := if reopen then none else s.closed }

inductive Action where
  | accept (batch : Batch)
  | publish (version : CommitId)
  | close (why : CloseReason)
  | rebuild

def step (s : State) : Action → State
  | .accept b => accept s b
  | .publish v =>
    if s.closed.isSome || s.known.contains v then s else { s with known := v :: s.known }
  | .close reason =>
    if s.closed.isSome || s.known.isEmpty then s else { s with closed := some reason }
  | .rebuild => { s with index := rebuild s.history }

/-- This is about losing *any* live landing, including a pending landing.
    Neither the published versions nor the number of remaining records matter. -/
theorem reopens_iff (s : State) (b : Batch) (closed : s.closed = some .landed) :
    (accept s b).closed = none ↔ ∃ e ∈ s.index.live, e.commit ∈ b.reverts := by
  simp [accept, closed, loss_iff]

theorem manual_stays_closed (s : State) (actions : List Action)
    (manual : s.closed = some .closed) :
    (actions.foldl step s).closed = some .closed := by
  induction actions generalizing s with
  | nil => exact manual
  | cons a rest ih =>
    apply ih
    cases a <;> simp [step, accept, manual]

theorem publish_commutes (s : State) (v : CommitId) (b : Batch) (h : s.closed = none) :
    step (accept s b) (.publish v) = accept (step s (.publish v)) b := by
  by_cases known : v ∈ s.known <;> simp [step, accept, h, known]

theorem late_publish (s : State) (v : CommitId) (bs : List Batch) (h : s.closed = none) :
    step (bs.foldl accept s) (.publish v) = bs.foldl accept (step s (.publish v)) := by
  induction bs generalizing s with
  | nil => rfl
  | cons b rest ih =>
    rw [List.foldl_cons, List.foldl_cons, ih _ (by simp [accept, h]), publish_commutes _ _ _ h]

theorem visible_iff (s : State) (e : Entry) :
    e ∈ visible s ↔ e ∈ s.index.live ∧ e.version ∈ s.known := by
  simp [visible]

theorem index_consistent (s : State) (actions : List Action) (ok : s.index = rebuild s.history) :
    let last := actions.foldl step s
    last.index = rebuild last.history := by
  induction actions generalizing s with
  | nil => exact ok
  | cons a rest ih =>
    apply ih
    cases a with
    | accept b =>
      simp only [step, accept, ok]
      exact resume_from_prefix s.history [b]
    | publish v => simp only [step]; split <;> exact ok
    | close why => simp only [step]; split <;> exact ok
    | rebuild => rfl

theorem rebuild_no_change (actions : List Action) :
    let last := actions.foldl step {}
    step last .rebuild = last := by
  let last := actions.foldl step ({} : State)
  have h : last.index = rebuild last.history := index_consistent {} actions rfl
  change { last with index := rebuild last.history } = last
  rw [← h]

end Landing
