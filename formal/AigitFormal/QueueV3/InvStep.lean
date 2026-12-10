import AigitFormal.QueueV3.InvMut

/-!
# QueueV3 `step`, `stepCrash`, and `Reachable` invariant preservation

Proves `Inv` preservation for `cancel`, `cancelChange`, `advance` (normal and crashed ref),
`setChecks`, `reconcile`, and hence for every `Step` and every `Reachable` state.
-/

namespace QueueV3

private theorem inv_cancel_entry {s : State} (h : Inv s) (href : s.refChain = s.dbChain)
    {pfx sfx : List Entry} {e : Entry} (hw : s.wanted = pfx ++ e :: sfx) :
    let ended : EndedEntry := {
      id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt,
      mainAt := dbMain s, cand := e.cand, outcome := .canceled
    }
    let s' := { s with wanted := pfx ++ sfx,
                       verdicts := delOptCandVerdicts s.verdicts (e.cand.map (·.commit)),
                       outcomes := s.outcomes ++ [ended] }
    Inv s' ∧ s'.refChain = s'.dbChain := by
  intro ended s'
  have he_mem : e ∈ s.wanted := by rw [hw]; simp
  have hsub : ∀ x ∈ pfx ++ sfx, x ∈ s.wanted := by
    intro x hx; rw [hw]; simp only [List.mem_append, List.mem_cons] at hx ⊢
    rcases hx with hx | hx <;> simp [hx]
  have hnd := h.wanted_ids_nodup
  rw [hw, List.map_append, List.map_cons] at hnd
  have hnd' := List.nodup_append.1 hnd
  have hnot_id : ∀ x ∈ pfx ++ sfx, x.id ≠ e.id := by
    intro x hx hEq
    simp only [List.mem_append] at hx
    rcases hx with hx | hx
    · exact hnd'.2.2 x.id (List.mem_map.2 ⟨x, hx, rfl⟩) e.id (by simp) hEq
    · exact (List.nodup_cons.1 hnd'.2.1).1 (List.mem_map.2 ⟨x, hx, hEq⟩)
  have hnd_new : ((pfx ++ sfx).map (·.id)).Nodup := by
    rw [List.map_append, List.nodup_append]
    exact ⟨hnd'.1, (List.nodup_cons.1 hnd'.2.1).2, fun a ha b hb =>
      hnd'.2.2 a ha b (List.mem_cons_of_mem _ hb)⟩
  refine ⟨{
    dbChain_nonempty := h.dbChain_nonempty
    ref_eq_or_cons := Or.inl href
    ref_strict_depth := h.ref_strict_depth
    ref_pending_valid := fun _ hcon => by
      have : s'.refChain = s'.dbChain := href
      rw [this] at hcon; have := congrArg List.length hcon; simp at this
    wanted_ids_lt := fun x hx => h.wanted_ids_lt x (hsub x hx)
    outcomes_ids_lt := fun o ho => by
      simp only [s', List.mem_append, List.mem_singleton] at ho
      rcases ho with ho | rfl
      · exact h.outcomes_ids_lt o ho
      · exact h.wanted_ids_lt e he_mem
    wanted_ids_nodup := hnd_new
    outcomes_ids_nodup := by
      simp only [s', List.map_append, List.map_singleton, List.nodup_append]
      refine ⟨h.outcomes_ids_nodup, by simp, ?_⟩
      intro a ha b hb
      simp only [List.mem_singleton] at hb; subst hb
      obtain ⟨o, ho, rfl⟩ := List.mem_map.1 ha
      exact fun heq => h.wanted_outcomes_disjoint e he_mem o ho heq.symm
    wanted_outcomes_disjoint := fun x hx o ho => by
      simp only [s', List.mem_append, List.mem_singleton] at ho
      rcases ho with ho | rfl
      · exact h.wanted_outcomes_disjoint x (hsub x hx) o ho
      · exact hnot_id x hx
    one_land_per_change := fun e1 h1 e2 h2 c v1 v2 hk1 hk2 =>
      h.one_land_per_change e1 (hsub e1 h1) e2 (hsub e2 h2) c v1 v2 hk1 hk2
    unique_active_kind := fun e1 h1 e2 h2 hk =>
      h.unique_active_kind e1 (hsub e1 h1) e2 (hsub e2 h2) hk
    active_land_newer_than_live := fun x hx c v hxk l hl hnr hlc =>
      h.active_land_newer_than_live x (hsub x hx) c v hxk l hl hnr hlc
    live_landings_unique := h.live_landings_unique
    landings_commit_nodup := h.landings_commit_nodup
    landings_on_dbChain := h.landings_on_dbChain
    active_cand_wf := fun x hx ec hxc => h.active_cand_wf x (hsub x hx) ec hxc
    db_cands_ended := fun c hc id' hid' =>
      let ⟨h1, h2⟩ := h.db_cands_ended c hc id' hid'
      ⟨fun x hx => h1 x (hsub x hx), h2⟩
    no_stale_cand_verdicts := fun by_ x hxc hv => by
      have hneE : e.cand.map (·.commit) ≠ some x := by
        intro heq; dsimp only [s'] at hv; rw [heq] at hv
        simp [delOptCandVerdicts, delCommitVerdicts] at hv
      have hvOld : s.verdicts by_ x ≠ none := by
        dsimp only [s'] at hv; rwa [delOptCandVerdicts_ne _ _ _ _ hneE] at hv
      rcases h.no_stale_cand_verdicts by_ x hxc hvOld with hdb | hact
      · exact Or.inl hdb
      · right
        obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 hact
        rw [hw] at hy; simp only [List.mem_append, List.mem_cons] at hy
        rcases hy with hy | rfl | hy
        · exact List.any_eq_true.2 ⟨y, by simp [s', hy], hyc⟩
        · exact absurd (beq_iff_eq.1 hyc) hneE
        · exact List.any_eq_true.2 ⟨y, by simp [s', hy], hyc⟩
    canceled_not_on_ref := fun o ho hcan c hc => by
      simp only [s', List.mem_append, List.mem_singleton] at ho
      rcases ho with ho | rfl
      · exact h.canceled_not_on_ref o ho hcan c hc
      · intro hid
        rw [href] at hc
        exact (h.db_cands_ended c hc e.id hid).1 e he_mem rfl
    outcomes_landed_on_db := fun o ho c hc => by
      simp only [s', List.mem_append, List.mem_singleton] at ho
      rcases ho with ho | rfl
      · exact h.outcomes_landed_on_db o ho c hc
      · simp [ended] at hc
    active_targets_on_db := fun x hx => h.active_targets_on_db x (hsub x hx)
    reverted_on_dbChain := h.reverted_on_dbChain
    closed_no_active_land := fun ch hch x hx v =>
      h.closed_no_active_land ch hch x (hsub x hx) v
  }, href⟩

private theorem inv_add_closed {s : State} (h : Inv s) (ch : ChangeId)
    (hno : ∀ e ∈ s.wanted, ∀ v, e.kind ≠ .land ch v) :
    Inv { s with closed := appendUnique s.closed ch } := {
  dbChain_nonempty := h.dbChain_nonempty
  ref_eq_or_cons := h.ref_eq_or_cons
  ref_strict_depth := h.ref_strict_depth
  ref_pending_valid := h.ref_pending_valid
  wanted_ids_lt := h.wanted_ids_lt
  outcomes_ids_lt := h.outcomes_ids_lt
  wanted_ids_nodup := h.wanted_ids_nodup
  outcomes_ids_nodup := h.outcomes_ids_nodup
  wanted_outcomes_disjoint := h.wanted_outcomes_disjoint
  one_land_per_change := h.one_land_per_change
  unique_active_kind := h.unique_active_kind
  active_land_newer_than_live := h.active_land_newer_than_live
  live_landings_unique := h.live_landings_unique
  landings_commit_nodup := h.landings_commit_nodup
  landings_on_dbChain := h.landings_on_dbChain
  active_cand_wf := h.active_cand_wf
  db_cands_ended := h.db_cands_ended
  no_stale_cand_verdicts := h.no_stale_cand_verdicts
  canceled_not_on_ref := h.canceled_not_on_ref
  outcomes_landed_on_db := h.outcomes_landed_on_db
  active_targets_on_db := h.active_targets_on_db
  reverted_on_dbChain := h.reverted_on_dbChain
  closed_no_active_land := fun ch' hch' x hx v => by
    rcases appendUnique_mem.1 hch' with hch' | rfl
    · exact h.closed_no_active_land ch' hch' x hx v
    · exact hno x hx v
}

private theorem inv_ext_ref {s : State} (h : Inv s) (href : s.refChain = s.dbChain) (eid : ExtId) :
    let c := Commit.ext eid (dbMain s)
    Inv { s with refChain := c :: s.refChain } ∧
    ({ s with refChain := c :: s.refChain } : State).refChain =
      c :: ({ s with refChain := c :: s.refChain } : State).dbChain := by
  intro c
  have hdep : commitDepth c = commitDepth (chainHead s.dbChain) + 1 := rfl
  have hcr_ref : c :: s.refChain = c :: s.dbChain := by rw [href]
  refine ⟨{
    dbChain_nonempty := h.dbChain_nonempty
    ref_eq_or_cons := Or.inr ⟨c, hcr_ref⟩
    ref_strict_depth := by
      rw [hcr_ref]
      exact strictDepth_cons_of_parent h.dbChain_nonempty h.db_strict_depth hdep
    ref_pending_valid := fun c' hc' => by
      rw [hcr_ref] at hc'; cases hc'
      exact ⟨rfl, Or.inl rfl⟩
    wanted_ids_lt := h.wanted_ids_lt
    outcomes_ids_lt := h.outcomes_ids_lt
    wanted_ids_nodup := h.wanted_ids_nodup
    outcomes_ids_nodup := h.outcomes_ids_nodup
    wanted_outcomes_disjoint := h.wanted_outcomes_disjoint
    one_land_per_change := h.one_land_per_change
    unique_active_kind := h.unique_active_kind
    active_land_newer_than_live := h.active_land_newer_than_live
    live_landings_unique := h.live_landings_unique
    landings_commit_nodup := h.landings_commit_nodup
    landings_on_dbChain := h.landings_on_dbChain
    active_cand_wf := h.active_cand_wf
    db_cands_ended := h.db_cands_ended
    no_stale_cand_verdicts := h.no_stale_cand_verdicts
    canceled_not_on_ref := fun o ho hcan x hx => by
      simp only [List.mem_cons] at hx
      rcases hx with rfl | hx
      · simp [c, commitEntryId]
      · exact h.canceled_not_on_ref o ho hcan x hx
    outcomes_landed_on_db := h.outcomes_landed_on_db
    active_targets_on_db := h.active_targets_on_db
    reverted_on_dbChain := h.reverted_on_dbChain
    closed_no_active_land := h.closed_no_active_land
  }, hcr_ref⟩

theorem inv_ext_both {s : State} (h : Inv s) (href : s.refChain = s.dbChain) (eid : ExtId) :
    let c := Commit.ext eid (dbMain s)
    Inv { s with refChain := c :: s.refChain, dbChain := c :: s.dbChain } ∧
    ({ s with refChain := c :: s.refChain, dbChain := c :: s.dbChain } : State).refChain =
      ({ s with refChain := c :: s.refChain, dbChain := c :: s.dbChain } : State).dbChain := by
  intro c
  obtain ⟨h1, href1⟩ := inv_ext_ref h href eid
  have happ : applyCommitToDb { s with refChain := c :: s.refChain } c =
      { s with refChain := c :: s.refChain, dbChain := c :: s.dbChain } := by
    simp [applyCommitToDb, c, commitTrailer]
  rw [← happ]
  exact h1.applyCommitToDb_cons href1

theorem step_inv (mf : MergeFn) {s : State} (h : Inv s) (act : Act) : Inv (step mf s act) := by
  cases act with
  | enqueue req at_ =>
    obtain ⟨h1, href1⟩ := reconcile_inv mf h
    obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
    obtain ⟨h3, href3⟩ := mutateEnqueue_inv req at_ h2 hq2.1
    exact (pass_inv mf h3 href3).1
  | cancel id exp =>
    dsimp only [step]
    obtain ⟨h1, href1⟩ := reconcile_inv mf h
    cases hc : cancelById id exp (dbMain (reconcile mf s)) (reconcile mf s).verdicts (reconcile mf s).wanted with
    | mk o pair =>
      rcases pair with ⟨wanted', v'⟩
      cases o with
      | none => exact h1
      | some ended =>
        obtain ⟨pfx, sfx, e, hw, _, rfl, rfl, rfl⟩ := cancelById_some hc
        exact (inv_cancel_entry h1 href1 hw).1
  | cancelChange ch =>
    dsimp only [step]
    obtain ⟨h1, href1⟩ := reconcile_inv mf h
    cases hc : cancelByChange ch (dbMain (reconcile mf s)) (reconcile mf s).verdicts (reconcile mf s).wanted with
    | mk o pair =>
      rcases pair with ⟨wanted', v'⟩
      cases o with
      | none =>
        have hno := cancelByChange_none (by rw [hc])
        exact inv_add_closed h1 ch hno
      | some ended =>
        obtain ⟨pfx, sfx, e, v0, hw, hek, rfl, rfl, rfl⟩ := cancelByChange_some hc
        have hcan := (inv_cancel_entry h1 href1 hw).1
        have he_mem : e ∈ (reconcile mf s).wanted := by rw [hw]; simp
        have hnd := h1.wanted_ids_nodup
        rw [hw, List.map_append, List.map_cons] at hnd
        have hnd' := List.nodup_append.1 hnd
        have hno : ∀ x ∈ pfx ++ sfx, ∀ vx, x.kind ≠ .land ch vx := by
          intro x hx vx hxk
          have hx_mem : x ∈ (reconcile mf s).wanted := by
            rw [hw]; simp only [List.mem_append, List.mem_cons] at hx ⊢
            rcases hx with hx | hx <;> simp [hx]
          have hid := h1.one_land_per_change x hx_mem e he_mem ch vx v0 hxk hek
          simp only [List.mem_append] at hx
          rcases hx with hx | hx
          · exact hnd'.2.2 x.id (List.mem_map.2 ⟨x, hx, rfl⟩) e.id (by simp) hid
          · exact (List.nodup_cons.1 hnd'.2.1).1 (List.mem_map.2 ⟨x, hx, hid⟩)
        exact inv_add_closed hcan ch hno
  | verdict by_ c dec =>
    obtain ⟨h1, href1⟩ := reconcile_inv mf h
    obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
    obtain ⟨h3, href3⟩ := mutateVerdict_inv by_ c dec h2 hq2.1
    exact (pass_inv mf h3 href3).1
  | advance eid exp =>
    dsimp only [step]
    obtain ⟨h1, href1⟩ := reconcile_inv mf h
    have hgo : Inv (if hasExt (reconcile mf s).dbChain eid = true then pass mf (reconcile mf s)
        else pass mf { reconcile mf s with
          refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain,
          dbChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).dbChain }) := by
      cases hext : hasExt (reconcile mf s).dbChain eid
      · simp only [Bool.false_eq_true, ite_false]
        obtain ⟨h2, href2⟩ := inv_ext_both h1 href1 eid
        exact (pass_inv mf h2 href2).1
      · simp only [ite_true]; exact (pass_inv mf h1 href1).1
    cases exp with
    | none => simpa using hgo
    | some m =>
      by_cases hm : m ∈ (reconcile mf s).dbChain
      · simpa [hm] using hgo
      · simp [hm]; exact h1
  | setChecks req =>
    exact {
      dbChain_nonempty := h.dbChain_nonempty
      ref_eq_or_cons := h.ref_eq_or_cons
      ref_strict_depth := h.ref_strict_depth
      ref_pending_valid := h.ref_pending_valid
      wanted_ids_lt := h.wanted_ids_lt
      outcomes_ids_lt := h.outcomes_ids_lt
      wanted_ids_nodup := h.wanted_ids_nodup
      outcomes_ids_nodup := h.outcomes_ids_nodup
      wanted_outcomes_disjoint := h.wanted_outcomes_disjoint
      one_land_per_change := h.one_land_per_change
      unique_active_kind := h.unique_active_kind
      active_land_newer_than_live := h.active_land_newer_than_live
      live_landings_unique := h.live_landings_unique
      landings_commit_nodup := h.landings_commit_nodup
      landings_on_dbChain := h.landings_on_dbChain
      active_cand_wf := h.active_cand_wf
      db_cands_ended := h.db_cands_ended
      no_stale_cand_verdicts := h.no_stale_cand_verdicts
      canceled_not_on_ref := h.canceled_not_on_ref
      outcomes_landed_on_db := h.outcomes_landed_on_db
      active_targets_on_db := h.active_targets_on_db
      reverted_on_dbChain := h.reverted_on_dbChain
      closed_no_active_land := h.closed_no_active_land
    }
  | reconcile =>
    exact (reconcile_inv mf h).1

theorem stepCrash_inv (mf : MergeFn) {s : State} (h : Inv s) (act : Act) (cp : CrashPoint) :
    Inv (stepCrash mf s act cp) := by
  cases act with
  | enqueue req at_ =>
    cases cp with
    | passAt idx =>
      dsimp only [stepCrash]
      obtain ⟨h1, href1⟩ := reconcile_inv mf h
      obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
      obtain ⟨h3, href3⟩ := mutateEnqueue_inv req at_ h2 hq2.1
      exact passCrash_inv mf idx h3 href3
    | passBeforeAt idx =>
      dsimp only [stepCrash]
      obtain ⟨h1, href1⟩ := reconcile_inv mf h
      exact passCrash_inv mf idx h1 href1
    | advanceRef => dsimp only [stepCrash]; exact step_inv mf h _
  | verdict by_ c dec =>
    cases cp with
    | passAt idx =>
      dsimp only [stepCrash]
      obtain ⟨h1, href1⟩ := reconcile_inv mf h
      obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
      obtain ⟨h3, href3⟩ := mutateVerdict_inv by_ c dec h2 hq2.1
      exact passCrash_inv mf idx h3 href3
    | passBeforeAt idx =>
      dsimp only [stepCrash]
      obtain ⟨h1, href1⟩ := reconcile_inv mf h
      exact passCrash_inv mf idx h1 href1
    | advanceRef => dsimp only [stepCrash]; exact step_inv mf h _
  | advance eid exp =>
    cases cp with
    | passAt idx =>
      dsimp only [stepCrash]
      obtain ⟨h1, href1⟩ := reconcile_inv mf h
      have hgo : Inv (if hasExt (reconcile mf s).dbChain eid = true then passCrash mf idx (reconcile mf s)
          else passCrash mf idx { reconcile mf s with
            refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain,
            dbChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).dbChain }) := by
        cases hext : hasExt (reconcile mf s).dbChain eid
        · simp only [Bool.false_eq_true, ite_false]
          obtain ⟨h2, href2⟩ := inv_ext_both h1 href1 eid
          exact passCrash_inv mf idx h2 href2
        · simp only [ite_true]; exact passCrash_inv mf idx h1 href1
      cases exp with
      | none => simpa using hgo
      | some m =>
        by_cases hm : m ∈ (reconcile mf s).dbChain
        · simpa [hm] using hgo
        · simp [hm]; exact h1
    | passBeforeAt _ => dsimp only [stepCrash]; exact step_inv mf h _
    | advanceRef =>
      dsimp only [stepCrash]
      obtain ⟨h1, href1⟩ := reconcile_inv mf h
      have hgo : Inv (if hasExt (reconcile mf s).dbChain eid = true then pass mf (reconcile mf s)
          else { reconcile mf s with
            refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain }) := by
        cases hext : hasExt (reconcile mf s).dbChain eid
        · simp only [Bool.false_eq_true, ite_false]
          exact (inv_ext_ref h1 href1 eid).1
        · simp only [ite_true]; exact (pass_inv mf h1 href1).1
      cases exp with
      | none => simpa using hgo
      | some m =>
        by_cases hm : m ∈ (reconcile mf s).dbChain
        · simpa [hm] using hgo
        · simp [hm]; exact h1
  | cancel _ _ => cases cp <;> (dsimp only [stepCrash]; exact step_inv mf h _)
  | cancelChange _ => cases cp <;> (dsimp only [stepCrash]; exact step_inv mf h _)
  | setChecks _ => cases cp <;> (dsimp only [stepCrash]; exact step_inv mf h _)
  | reconcile => cases cp <;> (dsimp only [stepCrash]; exact step_inv mf h _)

theorem Step_inv {mf : MergeFn} {s s' : State} (h : Inv s) (hst : Step mf s s') : Inv s' := by
  cases hst with
  | normal act => exact step_inv mf h act
  | crash act cp => exact stepCrash_inv mf h act cp

theorem reachable_inv {mf : MergeFn} {req0 : List CheckName} {s : State}
    (hr : Reachable mf req0 s) : Inv s := by
  induction hr with
  | init => exact Inv.init req0
  | step _ hst ih => exact Step_inv ih hst

end QueueV3
