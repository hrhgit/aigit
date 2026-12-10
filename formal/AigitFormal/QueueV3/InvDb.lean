import AigitFormal.QueueV3.Invariants

/-!
# QueueV3 `applyCommitToDb` and `syncDbFromRef` invariant preservation

Proves that recording a pending commit from `refChain` into SQLite preserves `Inv`, restores
`refChain = dbChain`, and strictly shrinks `wanted.length` whenever the commit is a candidate.
-/

namespace QueueV3

theorem pendingRefCommits_eq_nil {s : State} (h : s.refChain = s.dbChain) :
    pendingRefCommits s = [] := by
  simp [pendingRefCommits, h]

theorem pendingRefCommits_cons {s : State} {c : Commit} (h : s.refChain = c :: s.dbChain) :
    pendingRefCommits s = [c] := by
  simp [pendingRefCommits, h]

theorem syncDbFromRef_eq_of_eq {s : State} (h : s.refChain = s.dbChain) :
    syncDbFromRef s = s := by
  simp [syncDbFromRef, pendingRefCommits_eq_nil h]

theorem syncDbFromRef_cons {s : State} {c : Commit} (h : s.refChain = c :: s.dbChain) :
    syncDbFromRef s = applyCommitToDb s c := by
  simp [syncDbFromRef, pendingRefCommits_cons h]

theorem reconcile_eq_of_eq (mf : MergeFn) {s : State} (h : s.refChain = s.dbChain) :
    reconcile mf s = s := by
  simp [reconcile, pendingRefCommits_eq_nil h]

theorem reconcile_cons (mf : MergeFn) {s : State} {c : Commit} (h : s.refChain = c :: s.dbChain) :
    reconcile mf s = pass mf (applyCommitToDb s c) := by
  simp [reconcile, pendingRefCommits_cons h, syncDbFromRef_cons h]

theorem Inv.applyCommitToDb_cons {s : State} {c : Commit} (h : Inv s)
    (href : s.refChain = c :: s.dbChain) :
    Inv (applyCommitToDb s c) ∧ (applyCommitToDb s c).refChain = (applyCommitToDb s c).dbChain := by
  obtain ⟨_, hcand_or⟩ := h.ref_pending_valid c href
  have hc_not_db : c ∉ s.dbChain := by
    have hsd := h.ref_strict_depth; rw [href] at hsd; exact strictDepth_not_mem hsd
  rcases hcand_or with hnotcand | ⟨e, he_mem, htr, he_cand⟩
  · -- External commit (not a candidate)
    have htr_none : commitTrailer c = none := by
      cases c <;> simp [Commit.isCand] at hnotcand <;> rfl
    have hid_none : commitEntryId c = none := by
      cases c <;> simp [Commit.isCand] at hnotcand <;> rfl
    have happ : applyCommitToDb s c = { s with dbChain := c :: s.dbChain } := by
      simp [applyCommitToDb, htr_none]
    rw [happ]
    refine ⟨{
      dbChain_nonempty := by simp
      ref_eq_or_cons := Or.inl href
      ref_strict_depth := h.ref_strict_depth
      ref_pending_valid := fun _ hcon => by
        rw [href] at hcon
        have := congrArg List.length hcon; simp at this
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
      landings_on_dbChain := fun l hl => List.mem_cons_of_mem _ (h.landings_on_dbChain l hl)
      active_cand_wf := fun x hx ec hxc =>
        let ⟨h1, h2⟩ := h.active_cand_wf x hx ec hxc
        ⟨h1, List.mem_cons_of_mem _ h2⟩
      db_cands_ended := fun x hx id hid => by
        simp only [List.mem_cons] at hx
        rcases hx with rfl | hx
        · rw [hid_none] at hid; cases hid
        · exact h.db_cands_ended x hx id hid
      no_stale_cand_verdicts := fun by_ x hxc hv => by
        rcases h.no_stale_cand_verdicts by_ x hxc hv with hdb | hact
        · exact Or.inl (List.mem_cons_of_mem _ hdb)
        · exact Or.inr hact
      canceled_not_on_ref := h.canceled_not_on_ref
      outcomes_landed_on_db := fun o ho x hx =>
        let ⟨h1, h2⟩ := h.outcomes_landed_on_db o ho x hx
        ⟨List.mem_cons_of_mem _ h1, h2⟩
      active_targets_on_db := fun x hx =>
        let ⟨h1, h2⟩ := h.active_targets_on_db x hx
        ⟨fun l hl => List.mem_cons_of_mem _ (h1 l hl),
         fun to up hrb => let ⟨a, b⟩ := h2 to up hrb; ⟨List.mem_cons_of_mem _ a, List.mem_cons_of_mem _ b⟩⟩
      reverted_on_dbChain := fun r hr => List.mem_cons_of_mem _ (h.reverted_on_dbChain r hr)
      closed_no_active_land := h.closed_no_active_land
    }, href⟩
  · -- Candidate commit `c` matching unique active entry `e`
    obtain ⟨hmk, _⟩ := h.active_cand_wf e he_mem _ he_cand
    dsimp only at hmk
    have hc_id : commitEntryId c = some e.id := by rw [hmk, mkCand_entryId]
    have hsplit : ∃ pfx sfx, s.wanted = pfx ++ e :: sfx ∧ ∀ x ∈ pfx, x.kind ≠ e.kind := by
      obtain ⟨pfx, sfx, hw⟩ := List.append_of_mem he_mem
      refine ⟨pfx, sfx, hw, ?_⟩
      intro x hx hxk
      have hx_mem : x ∈ s.wanted := by rw [hw]; simp [hx]
      have hid := h.unique_active_kind x hx_mem e he_mem hxk
      have hnd := h.wanted_ids_nodup
      rw [hw, List.map_append, List.map_cons, List.nodup_append] at hnd
      exact hnd.2.2 x.id (List.mem_map.2 ⟨x, hx, rfl⟩) e.id (by simp) hid
    obtain ⟨pfx, sfx, hw, hpfx⟩ := hsplit
    have hpop : popEntryByKind e.kind s.wanted = (some e, pfx ++ sfx) := by
      rw [hw]; exact popEntryByKind_of_unique rfl hpfx
    have he_not_rem : ∀ x ∈ pfx ++ sfx, x.id ≠ e.id := by
      have hnd := h.wanted_ids_nodup
      rw [hw, List.map_append, List.map_cons] at hnd
      have hnd' := List.nodup_append.1 hnd
      intro x hx hEq
      simp only [List.mem_append] at hx
      rcases hx with hx | hx
      · exact hnd'.2.2 x.id (List.mem_map.2 ⟨x, hx, rfl⟩) e.id (by simp) hEq
      · exact (List.nodup_cons.1 hnd'.2.1).1 (List.mem_map.2 ⟨x, hx, hEq⟩)
    have hrem_sub : ∀ x ∈ pfx ++ sfx, x ∈ s.wanted := by
      intro x hx; rw [hw]; simp only [List.mem_append, List.mem_cons] at hx ⊢
      rcases hx with hx | hx <;> simp [hx]
    have hrem_nodup : ((pfx ++ sfx).map (·.id)).Nodup := by
      have hnd := h.wanted_ids_nodup
      rw [hw, List.map_append, List.map_cons] at hnd
      have hnd' := List.nodup_append.1 hnd
      rw [List.map_append, List.nodup_append]
      exact ⟨hnd'.1, (List.nodup_cons.1 hnd'.2.1).2, fun a ha b hb =>
        hnd'.2.2 a ha b (List.mem_cons_of_mem _ hb)⟩
    have hdb_eq : (applyCommitToDb s c).dbChain = c :: s.dbChain := by
      simp [applyCommitToDb, htr]
    have href_eq : (applyCommitToDb s c).refChain = c :: s.dbChain := by
      simp [applyCommitToDb, htr, href]
    have hw_eq : (applyCommitToDb s c).wanted = pfx ++ sfx := by
      simp [applyCommitToDb, htr, hpop]
    have hv_eq : (applyCommitToDb s c).verdicts = s.verdicts := by
      simp [applyCommitToDb, htr, hpop, he_cand]
    let ended : EndedEntry := {
      id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt,
      mainAt := dbMain s, cand := some { commit := c, base := dbMain s }, outcome := .landed c
    }
    have ho_eq : (applyCommitToDb s c).outcomes = s.outcomes ++ [ended] := by
      simp [applyCommitToDb, htr, hpop, ended]
    have hnext_eq : (applyCommitToDb s c).nextId = s.nextId := by
      simp [applyCommitToDb, htr]
    have hrev_mono : ∀ x ∈ s.reverted, x ∈ (applyCommitToDb s c).reverted := by
      intro x hx
      simp only [applyCommitToDb, htr]
      cases e.kind with
      | land _ _ => exact hx
      | revert l => exact appendUnique_mem.2 (Or.inl hx)
      | rollback to up => exact appendUniqueAll_mem.2 (Or.inl hx)
    refine ⟨?_, by rw [href_eq, hdb_eq]⟩
    refine {
      dbChain_nonempty := by rw [hdb_eq]; simp
      ref_eq_or_cons := Or.inl (by rw [href_eq, hdb_eq])
      ref_strict_depth := by rw [href_eq, ← href]; exact h.ref_strict_depth
      ref_pending_valid := fun _ hcon => by
        rw [href_eq, hdb_eq] at hcon
        have := congrArg List.length hcon; simp at this
      wanted_ids_lt := fun x hx => by
        rw [hw_eq] at hx; rw [hnext_eq]; exact h.wanted_ids_lt x (hrem_sub x hx)
      outcomes_ids_lt := fun o ho => by
        rw [ho_eq, List.mem_append, List.mem_singleton] at ho
        rw [hnext_eq]
        rcases ho with ho | rfl
        · exact h.outcomes_ids_lt o ho
        · exact h.wanted_ids_lt e he_mem
      wanted_ids_nodup := by rw [hw_eq]; exact hrem_nodup
      outcomes_ids_nodup := by
        rw [ho_eq, List.map_append, List.map_singleton, List.nodup_append]
        refine ⟨h.outcomes_ids_nodup, by simp, ?_⟩
        intro a ha b hb
        simp only [List.mem_singleton] at hb; subst hb
        obtain ⟨o, ho, rfl⟩ := List.mem_map.1 ha
        exact fun heq => h.wanted_outcomes_disjoint e he_mem o ho heq.symm
      wanted_outcomes_disjoint := fun x hx o ho => by
        rw [hw_eq] at hx; rw [ho_eq, List.mem_append, List.mem_singleton] at ho
        rcases ho with ho | rfl
        · exact h.wanted_outcomes_disjoint x (hrem_sub x hx) o ho
        · exact he_not_rem x hx
      one_land_per_change := fun e1 h1 e2 h2 ch v1 v2 hk1 hk2 => by
        rw [hw_eq] at h1 h2
        exact h.one_land_per_change e1 (hrem_sub e1 h1) e2 (hrem_sub e2 h2) ch v1 v2 hk1 hk2
      unique_active_kind := fun e1 h1 e2 h2 hk => by
        rw [hw_eq] at h1 h2
        exact h.unique_active_kind e1 (hrem_sub e1 h1) e2 (hrem_sub e2 h2) hk
      active_land_newer_than_live := fun x hx ch v hxk l hl hnr hlc => by
        rw [hw_eq] at hx
        have hx_old := hrem_sub x hx
        have hnr_old : l.commit ∉ s.reverted := fun hm => hnr (hrev_mono _ hm)
        simp only [applyCommitToDb, htr] at hl
        cases hk : e.kind with
        | land ech ev =>
          rw [hk] at hl
          simp only [List.mem_append, List.mem_singleton] at hl
          rcases hl with hl | rfl
          · exact h.active_land_newer_than_live x hx_old ch v hxk l hl hnr_old hlc
          · exfalso
            have hid := h.one_land_per_change x hx_old e he_mem ch v ev hxk (hlc ▸ hk)
            exact he_not_rem x hx hid
        | revert _ =>
          rw [hk] at hl
          exact h.active_land_newer_than_live x hx_old ch v hxk l hl hnr_old hlc
        | rollback _ _ =>
          rw [hk] at hl
          exact h.active_land_newer_than_live x hx_old ch v hxk l hl hnr_old hlc
      live_landings_unique := fun l1 h1 l2 h2 nr1 nr2 hc_eq hv_eq => by
        have nr1' : l1.commit ∉ s.reverted := fun hm => nr1 (hrev_mono _ hm)
        have nr2' : l2.commit ∉ s.reverted := fun hm => nr2 (hrev_mono _ hm)
        simp only [applyCommitToDb, htr] at h1 h2
        cases hk : e.kind with
        | land ech ev =>
          rw [hk] at h1 h2
          simp only [List.mem_append, List.mem_singleton] at h1 h2
          rcases h1 with h1 | rfl <;> rcases h2 with h2 | rfl
          · exact h.live_landings_unique l1 h1 l2 h2 nr1' nr2' hc_eq hv_eq
          · exfalso
            dsimp only at hc_eq hv_eq
            have hlt := h.active_land_newer_than_live e he_mem ech ev hk l1 h1 nr1' hc_eq
            exact Nat.lt_irrefl _ (hv_eq ▸ hlt)
          · exfalso
            dsimp only at hc_eq hv_eq
            have hlt := h.active_land_newer_than_live e he_mem ech ev hk l2 h2 nr2' hc_eq.symm
            exact Nat.lt_irrefl _ (hv_eq.symm ▸ hlt)
          · rfl
        | revert _ =>
          rw [hk] at h1 h2
          exact h.live_landings_unique l1 h1 l2 h2 nr1' nr2' hc_eq hv_eq
        | rollback _ _ =>
          rw [hk] at h1 h2
          exact h.live_landings_unique l1 h1 l2 h2 nr1' nr2' hc_eq hv_eq
      landings_commit_nodup := by
        simp only [applyCommitToDb, htr]
        cases hk : e.kind with
        | land ech ev =>
          rw [List.map_append, List.map_singleton, List.nodup_append]
          refine ⟨h.landings_commit_nodup, by simp, ?_⟩
          intro a ha b hb
          simp only [List.mem_singleton] at hb; subst hb
          obtain ⟨l, hl, rfl⟩ := List.mem_map.1 ha
          exact fun heq => hc_not_db (heq ▸ h.landings_on_dbChain l hl)
        | revert _ => exact h.landings_commit_nodup
        | rollback _ _ => exact h.landings_commit_nodup
      landings_on_dbChain := fun l hl => by
        rw [hdb_eq]
        simp only [applyCommitToDb, htr] at hl
        cases hk : e.kind with
        | land ech ev =>
          rw [hk] at hl
          simp only [List.mem_append, List.mem_singleton] at hl
          rcases hl with hl | rfl
          · exact List.mem_cons_of_mem _ (h.landings_on_dbChain l hl)
          · exact List.mem_cons_self ..
        | revert _ =>
          rw [hk] at hl
          exact List.mem_cons_of_mem _ (h.landings_on_dbChain l hl)
        | rollback _ _ =>
          rw [hk] at hl
          exact List.mem_cons_of_mem _ (h.landings_on_dbChain l hl)
      active_cand_wf := fun x hx ec hxc => by
        rw [hw_eq] at hx; rw [hdb_eq]
        obtain ⟨h1, h2⟩ := h.active_cand_wf x (hrem_sub x hx) ec hxc
        exact ⟨h1, List.mem_cons_of_mem _ h2⟩
      db_cands_ended := fun x hx id hid => by
        rw [hdb_eq, List.mem_cons] at hx; rw [hw_eq, hnext_eq]
        rcases hx with rfl | hx
        · rw [hc_id] at hid; cases hid
          exact ⟨fun y hy => he_not_rem y hy, h.wanted_ids_lt e he_mem⟩
        · obtain ⟨h1, h2⟩ := h.db_cands_ended x hx id hid
          exact ⟨fun y hy => h1 y (hrem_sub y hy), h2⟩
      no_stale_cand_verdicts := fun by_ x hxc hv => by
        rw [hv_eq] at hv; rw [hdb_eq]; unfold isActiveCand; rw [hw_eq]
        rcases h.no_stale_cand_verdicts by_ x hxc hv with hdb | hact
        · exact Or.inl (List.mem_cons_of_mem _ hdb)
        · obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 hact
          by_cases hye : y.id = e.id
          · have hyeq := h.active_entry_eq_of_id hy he_mem hye
            subst hyeq
            simp [he_cand] at hyc
            exact Or.inl (by rw [hyc]; exact List.mem_cons_self ..)
          · right
            have hy_rem : y ∈ pfx ++ sfx := by
              rw [hw] at hy; simp only [List.mem_append, List.mem_cons] at hy ⊢
              rcases hy with hy | rfl | hy
              · exact Or.inl hy
              · exact absurd rfl hye
              · exact Or.inr hy
            exact List.any_eq_true.2 ⟨y, hy_rem, hyc⟩
      canceled_not_on_ref := fun o ho hcan x hx => by
        rw [ho_eq, List.mem_append, List.mem_singleton] at ho
        rw [href_eq, ← href] at hx
        rcases ho with ho | rfl
        · exact h.canceled_not_on_ref o ho hcan x hx
        · simp [ended] at hcan
      outcomes_landed_on_db := fun o ho x hx => by
        rw [ho_eq, List.mem_append, List.mem_singleton] at ho; rw [hdb_eq]
        rcases ho with ho | rfl
        · obtain ⟨h1, h2⟩ := h.outcomes_landed_on_db o ho x hx
          exact ⟨List.mem_cons_of_mem _ h1, h2⟩
        · simp only [ended, Outcome.landed.injEq] at hx
          subst hx
          exact ⟨List.mem_cons_self .., hc_id⟩
      active_targets_on_db := fun x hx => by
        rw [hw_eq] at hx; rw [hdb_eq]
        obtain ⟨h1, h2⟩ := h.active_targets_on_db x (hrem_sub x hx)
        exact ⟨fun l hl => List.mem_cons_of_mem _ (h1 l hl),
               fun to up hrb => let ⟨a, b⟩ := h2 to up hrb; ⟨List.mem_cons_of_mem _ a, List.mem_cons_of_mem _ b⟩⟩
      reverted_on_dbChain := fun r hr => by
        rw [hdb_eq]
        simp only [applyCommitToDb, htr] at hr
        cases hk : e.kind with
        | land _ _ =>
          rw [hk] at hr; exact List.mem_cons_of_mem _ (h.reverted_on_dbChain r hr)
        | revert l =>
          rw [hk] at hr
          rcases appendUnique_mem.1 hr with hr | rfl
          · exact List.mem_cons_of_mem _ (h.reverted_on_dbChain r hr)
          · exact List.mem_cons_of_mem _ ((h.active_targets_on_db e he_mem).1 r hk)
        | rollback to up =>
          rw [hk] at hr
          rcases appendUniqueAll_mem.1 hr with hr | hr
          · exact List.mem_cons_of_mem _ (h.reverted_on_dbChain r hr)
          · obtain ⟨l, hl, rfl⟩ := List.mem_map.1 hr
            exact List.mem_cons_of_mem _ (h.landings_on_dbChain l (List.mem_filter.1 hl).1)
      closed_no_active_land := fun ch hch x hx v => by
        have hcl_eq : (applyCommitToDb s c).closed = s.closed := by simp [applyCommitToDb, htr]
        rw [hcl_eq] at hch; rw [hw_eq] at hx
        exact h.closed_no_active_land ch hch x (hrem_sub x hx) v
    }

theorem applyCommitToDb_wanted_lt {s : State} {c : Commit} (h : Inv s)
    (href : s.refChain = c :: s.dbChain) (hcand : c.isCand = true) :
    (applyCommitToDb s c).wanted.length < s.wanted.length := by
  obtain ⟨_, hcand_or⟩ := h.ref_pending_valid c href
  rcases hcand_or with hfalse | ⟨e, he_mem, htr, _⟩
  · rw [hcand] at hfalse; cases hfalse
  · obtain ⟨pfx, sfx, hw⟩ := List.append_of_mem he_mem
    have hpfx : ∀ x ∈ pfx, x.kind ≠ e.kind := by
      intro x hx hxk
      have hx_mem : x ∈ s.wanted := by rw [hw]; simp [hx]
      have hid := h.unique_active_kind x hx_mem e he_mem hxk
      have hnd := h.wanted_ids_nodup
      rw [hw, List.map_append, List.map_cons, List.nodup_append] at hnd
      exact hnd.2.2 x.id (List.mem_map.2 ⟨x, hx, rfl⟩) e.id (by simp) hid
    have hpop : popEntryByKind e.kind s.wanted = (some e, pfx ++ sfx) := by
      rw [hw]; exact popEntryByKind_of_unique rfl hpfx
    have hw_eq : (applyCommitToDb s c).wanted = pfx ++ sfx := by
      simp [applyCommitToDb, htr, hpop]
    rw [hw_eq, hw]; simp

end QueueV3
