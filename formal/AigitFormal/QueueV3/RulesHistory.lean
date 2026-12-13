import AigitFormal.QueueV3.Rules

/-! An allocated entry no longer in the queue cannot be touched by any later action.
Track its exact records in both histories, including the ref-before-DB crash window. -/

namespace QueueV3.Rules

structure Frozen (i : EntryId) (ends : List EndedEntry) (refs : List Commit) (s : State) : Prop where
  allocated : i < s.nextId
  absent : ∀ e ∈ s.wanted, e.id ≠ i
  ended : s.outcomes.filter (·.id == i) = ends
  history : s.refChain.filter (fun c => commitEntryId c == some i) = refs

variable {i : EntryId} {ends : List EndedEntry} {refs : List Commit}
  {s : State} {w : World} {e : Entry}

private theorem Frozen.record (h : Frozen i ends refs s) (c : Commit) :
    Frozen i ends refs (applyCommitToDb s c) := by
  unfold applyCommitToDb
  cases ht : commitTrailer c with
  | none => exact ⟨h.allocated, h.absent, h.ended, h.history⟩
  | some k =>
    dsimp only
    cases hp : popEntryByKind k s.wanted with
    | mk popped rest =>
      cases popped with
      | none =>
        have heq := (popEntryByKind_none (k := k) (es := s.wanted) (by rw [hp])).1
        rw [hp] at heq
        change rest = s.wanted at heq
        subst rest
        exact ⟨h.allocated, h.absent, h.ended, h.history⟩
      | some x =>
        obtain ⟨_, p, q, hw, hr, _⟩ := popEntryByKind_some hp
        have hx := h.absent x (by rw [hw]; simp)
        refine ⟨h.allocated, ?_, ?_, h.history⟩
        · intro y hy
          change y ∈ rest at hy
          apply h.absent
          rw [hw]
          rw [hr] at hy
          simp only [List.mem_append, List.mem_cons] at *
          exact hy.imp_right Or.inr
        · simp [hx, h.ended]

private theorem Frozen.sync (h : Frozen i ends refs w.db) :
    Frozen i ends refs (sync w).db := by
  suffices ∀ (cs : List Commit) (s : State), Frozen i ends refs s →
      Frozen i ends refs (cs.foldl applyCommitToDb s) from this _ _ h
  intro cs
  induction cs with
  | nil => exact fun _ hs => hs
  | cons c cs ih => exact fun _ hs => ih _ (hs.record c)

private theorem Frozen.finish (h : Frozen i ends refs w.db) (he : e.id ≠ i) (o : Outcome) :
    Frozen i ends refs (finish w e o).db := by
  exact ⟨h.allocated, fun x hx => h.absent x (List.mem_of_mem_erase hx),
    by simp [Rules.finish, he, h.ended], h.history⟩

private theorem replace_ids (es : List Entry) (a b : Entry) (he : a.id = b.id) :
    (es.replace a b).map Entry.id = es.map Entry.id := by
  induction es with
  | nil => rfl
  | cons x xs ih =>
    by_cases hx : x = a
    · simp [hx, List.replace, he]
    · simp [List.replace, beq_false_of_ne (Ne.symm hx), ih]

private theorem Frozen.install (h : Frozen i ends refs w.db) (x : Entry) (lines : Lines) :
    Frozen i ends refs (install w x lines).1.db := by
  simp only [Rules.install]
  split
  · exact h
  refine ⟨h.allocated, ?_, h.ended, h.history⟩
  intro y hy he
  have hm := List.mem_map_of_mem (f := Entry.id) hy
  dsimp only at hm
  rw [replace_ids] at hm
  case he => rfl
  obtain ⟨z, hz, hid⟩ := List.mem_map.mp hm
  exact h.absent z hz (hid.trans he)

private theorem Frozen.prepare (h : Frozen i ends refs w.db) (he : e.id ≠ i) :
    Frozen i ends refs (prepare w e).1.db := by
  unfold Rules.prepare
  cases evaluate w e.kind with
  | clean lines => exact h.install e lines
  | conflict | noop => exact h.finish he _

private theorem Frozen.target (h : Frozen i ends refs w.db) (c : Commit) :
    Frozen i ends refs (Rules.target w c).db := by
  unfold Rules.target
  have hmem : ∀ x ∈ w.db.wanted.filter (matchesCommit c), x.id ≠ i :=
    fun x hx => h.absent x (List.mem_filter.mp hx).1
  generalize w.db.wanted.filter (matchesCommit c) = xs at hmem ⊢
  induction xs generalizing w with
  | nil => exact h
  | cons x xs ih =>
    exact ih (h.prepare (hmem x (by simp))) (fun y hy => hmem y (List.mem_cons_of_mem x hy))

private theorem Frozen.write (h : Frozen i ends refs w.db) (b : CheckName) (c : Commit)
    (d : Option Decision) : Frozen i ends refs (writeVerdict w b c d).1.db := by
  have ht : Frozen i ends refs (Rules.target w c).db := h.target c
  simp only [writeVerdict, mutateVerdict]
  split
  · exact ⟨ht.allocated, ht.absent, ht.ended, ht.history⟩
  · exact ht

theorem prepared_commit {next : World} {ready : Entry}
    (hp : prepare w e = (next, some ready)) :
    ready.id = e.id ∧ ready.kind = e.kind ∧
      ready.cand = some ⟨mkCand (dbMain w.db) e.id e.kind, dbMain w.db⟩ ∧
      next.db.dbChain = w.db.dbChain ∧ next.db.required = w.db.required ∧
      ∃ lines, evaluate w e.kind = .clean lines := by
  unfold prepare at hp
  cases he : evaluate w e.kind <;> rw [he] at hp
  · simp only [install] at hp
    split at hp
    · rename_i same
      simp only [Bool.and_eq_true, beq_iff_eq] at same
      have hc := congrArg Entry.cand same.1
      cases hp
      exact ⟨rfl, rfl, hc, rfl, rfl, _, rfl⟩
    · cases hp
      exact ⟨rfl, rfl, rfl, rfl, rfl, _, rfl⟩
  · cases hp
  · cases hp

private theorem Frozen.scan (h : Frozen i ends refs w.db) (es : List Entry)
    (skip : ∀ x ∈ es, x.id ≠ i) : Frozen i ends refs (scan w es).1.db := by
  induction es generalizing w with
  | nil => exact h
  | cons x xs ih =>
    have hx := skip x (by simp)
    have rest := fun y hy => skip y (List.mem_cons_of_mem x hy)
    have hn := h.prepare hx
    rw [Rules.scan]
    cases hp : Rules.prepare w x with
    | mk next ready =>
      rw [hp] at hn
      change Frozen i ends refs next.db at hn
      cases ready with
      | none => exact ih hn rest
      | some y =>
        obtain ⟨hid, _, hc, _⟩ := prepared_commit hp
        dsimp only [review]
        rw [hc]
        cases firstFail next.db.required next.db.verdicts y with
        | some b => exact ih (hn.finish (by rw [hid]; exact hx) (.rejected (.hook b))) rest
        | none =>
          dsimp only
          split
          · exact ⟨hn.allocated, hn.absent, hn.ended, by simp [mkCand_entryId, hx, hn.history]⟩
          · exact ih hn rest

private theorem Frozen.rounds (h : Frozen i ends refs w.db) (crash : Bool) (n : Nat) :
    Frozen i ends refs (rounds crash n w).db := by
  induction n generalizing w with
  | zero => exact h
  | succ n ih =>
    have hs := h.scan w.db.wanted h.absent
    rw [Rules.rounds]
    dsimp only
    split
    · exact ih hs.sync
    · exact hs

private theorem Frozen.reconcile (h : Frozen i ends refs w.db) :
    Frozen i ends refs (reconcile w).db := by
  unfold Rules.reconcile
  split
  · exact h
  · exact h.sync.rounds _ _

private theorem Frozen.push (h : Frozen i ends refs s) (k : EntryKind) (t : Nat) :
    Frozen i ends refs { s with
      wanted := s.wanted ++ [⟨s.nextId, k, t, none⟩], nextId := s.nextId + 1 } := by
  refine ⟨Nat.lt_succ_of_lt h.allocated, ?_, h.ended, h.history⟩
  intro e he
  simp only [List.mem_append, List.mem_singleton] at he
  rcases he with he | rfl
  · exact h.absent _ he
  · exact Nat.ne_of_gt h.allocated

private theorem Frozen.mutate (h : Frozen i ends refs s) (req : EnqReq) (t : Nat) :
    Frozen i ends refs (mutateEnqueue req t s) := by
  cases req with
  | land c v =>
    simp only [mutateEnqueue]
    repeat' first | exact h | exact h.push _ _ | split
    rename_i hr
    obtain ⟨p, q, x, _, hw, _, hnew, _⟩ := replaceInPlace_true
      (show replaceInPlace c v s.verdicts s.wanted =
        (true, (replaceInPlace c v s.verdicts s.wanted).2) by rw [← hr])
    refine ⟨h.allocated, ?_, h.ended, h.history⟩
    have ha := h.absent
    rw [hw] at ha
    simp only [hnew, List.mem_append, List.mem_cons, or_imp, forall_and, forall_eq] at ha ⊢
    exact ha
  | revert | rollback =>
    simp only [mutateEnqueue]
    repeat' first | exact h | exact h.push _ _ | split

private theorem Frozen.enqueue (h : Frozen i ends refs w.db) (req : EnqReq) (t : Nat) :
    Frozen i ends refs (enqueue w req t).1.db := by
  let s := lookupState w req
  have hl : Frozen i (s.outcomes.filter (·.id == i)) refs s :=
    ⟨h.allocated, h.absent, rfl, h.history⟩
  have hm := hl.mutate req t
  exact ⟨hm.allocated, hm.absent, h.ended, hm.history⟩

theorem Frozen.step (h : Frozen i ends refs w.db) (a : Action) :
    Frozen i ends refs (step w a).world.db := by
  cases a with
  | setUnion => exact h
  | setChecks => exact ⟨h.allocated, h.absent, h.ended, h.history⟩
  | main => exact h.reconcile
  | queue => exact h.reconcile.rounds _ _
  | enqueue req t =>
    have he := h.reconcile.enqueue req t
    simp only [Rules.step]
    split
    · exact he.rounds _ _
    · exact he
  | cancel id =>
    simp only [Rules.step]
    split
    · rename_i x hx
      exact h.reconcile.finish (h.reconcile.absent x (List.mem_of_find?_eq_some hx)) _
    · exact h.reconcile
  | verdict b c d crash => exact (h.reconcile.write b c d).rounds _ _

theorem terminal_immutable (h : Frozen i ends refs w.db) (actions : List Action) :
    Frozen i ends refs (run w actions).db := by
  induction actions generalizing w with
  | nil => exact h
  | cons a _ ih => exact ih (h.step a)

/-- A successful cancel on a reconciled, well-formed queue seals both histories. -/
theorem canceled_never_lands (h : Inv w.db) (href : w.db.refChain = w.db.dbChain)
    (found : w.db.wanted.find? (·.id == i) = some e) (actions : List Action) :
    Frozen i [⟨i, e.kind, e.enqueuedAt, dbMain w.db, e.cand, .canceled⟩] []
      (run (step w (.cancel i)).world actions).db := by
  apply terminal_immutable
  have hr : reconcile w = w := by simp [reconcile, href]
  have he := List.mem_of_find?_eq_some found
  have hid : e.id = i := by simpa using List.find?_some found
  subst i
  simp only [step, hr, found]
  refine ⟨h.wanted_ids_lt e he, ?_, ?_, ?_⟩
  · have nd : w.db.wanted.Nodup :=
      List.Pairwise.of_map Entry.id (fun _ _ hn eq => hn (congrArg Entry.id eq)) h.wanted_ids_nodup
    intro x hx eq
    have hxe := h.active_entry_eq_of_id (List.mem_of_mem_erase hx) he eq
    subst x
    exact nd.not_mem_erase hx
  · have empty : w.db.outcomes.filter (·.id == e.id) = [] := by
      apply List.filter_eq_nil_iff.mpr
      exact fun o ho eq => h.wanted_outcomes_disjoint e he o ho (beq_iff_eq.mp eq).symm
    simp [finish, empty]
  · apply List.filter_eq_nil_iff.mpr
    intro c hc eq
    exact (h.db_cands_ended c (href ▸ hc) e.id (beq_iff_eq.mp eq)).1 e he rfl

/-- The actual pending candidate is recorded before any new merge decision. Further
passes and changes to rules or checks cannot remove that exact outcome. -/
theorem recover_after_crash (h : Inv w.db) {c : Commit}
    (href : w.db.refChain = c :: w.db.dbChain) (hc : c.isCand = true)
    (actions : List Action) :
    ∃ o ∈ (run (reconcile w) actions).db.outcomes, o.outcome = .landed c := by
  have hs : (sync w).db = applyCommitToDb w.db c := syncDbFromRef_cons href
  have hi : Inv (sync w).db := hs.symm ▸ (h.applyCommitToDb_cons href).1
  obtain ⟨_, hvalid⟩ := h.ref_pending_valid c href
  obtain ⟨x, hx, ht, _⟩ := hvalid.resolve_left (by simp [hc])
  have recorded : ∃ o ∈ (sync w).db.outcomes, o.outcome = .landed c := by
    rw [hs]
    cases hp : popEntryByKind x.kind w.db.wanted with
    | mk popped rest =>
      cases popped with
      | none =>
        exact False.elim ((popEntryByKind_none (k := x.kind) (es := w.db.wanted)
          (by rw [hp])).2 x hx rfl)
      | some y => simp [applyCommitToDb, ht, hp]
  obtain ⟨o, ho, he⟩ := recorded
  obtain ⟨hdb, hid⟩ := hi.outcomes_landed_on_db o ho c he
  obtain ⟨ha, hlt⟩ := hi.db_cands_ended c hdb o.id hid
  let log := (sync w).db.outcomes.filter (·.id == o.id)
  let commits := (sync w).db.refChain.filter (fun x => commitEntryId x == some o.id)
  have frozen : Frozen o.id log commits (sync w).db := ⟨hlt, ha, rfl, rfl⟩
  have moved : w.db.refChain ≠ w.db.dbChain := by
    rw [href]
    intro eq
    have := congrArg List.length eq
    simp at this
  have sealed : Frozen o.id log commits (reconcile w).db := by
    simp only [reconcile, beq_false_of_ne moved, Bool.false_eq_true, ite_false]
    exact frozen.rounds _ _
  have same := (terminal_immutable sealed actions).ended
  have hm : o ∈ log := List.mem_filter.mpr ⟨ho, by simp⟩
  rw [← same] at hm
  exact ⟨o, (List.mem_filter.mp hm).1, he⟩

end QueueV3.Rules
