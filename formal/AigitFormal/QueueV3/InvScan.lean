import AigitFormal.QueueV3.InvDb

/-!
# QueueV3 `passScan` invariant preservation

Proves `ScanInv` preservation across `ensureCand` and `passScan`: when `passScan` finishes with
`.done s'`, `s'` satisfies `Inv` and `Quiescent`; when it lands a candidate `.landed sCr cand`,
`sCr` satisfies `Inv` with `sCr.refChain = cand :: sCr.dbChain` and `cand.isCand = true`.
-/

namespace QueueV3

/-- Loop invariant for `passScan mf s keptRev rem`. -/
def ScanInv (s : State) (keptRev rem : List Entry) : Prop :=
  let sFull := { s with wanted := keptRev.reverse ++ rem }
  Inv sFull ∧ sFull.refChain = sFull.dbChain ∧ ∀ e ∈ keptRev, QuiescentEntry sFull e

private theorem isActiveCand_split {s : State} {e : Entry} {keptRev rest : List Entry} {x : Commit} :
    isActiveCand { s with wanted := keptRev.reverse ++ e :: rest } x = true ↔
    e.cand.map (·.commit) = some x ∨ isActiveCand { s with wanted := keptRev.reverse ++ rest } x = true := by
  simp only [isActiveCand, List.any_eq_true, beq_iff_eq, List.mem_append, List.mem_cons]
  constructor
  · rintro ⟨y, hy | rfl | hy, hyc⟩
    · exact Or.inr ⟨y, Or.inl hy, hyc⟩
    · exact Or.inl hyc
    · exact Or.inr ⟨y, Or.inr hy, hyc⟩
  · rintro (he | ⟨y, hy | hy, hyc⟩)
    · exact ⟨e, Or.inr (Or.inl rfl), he⟩
    · exact ⟨y, Or.inl hy, hyc⟩
    · exact ⟨y, Or.inr (Or.inr hy), hyc⟩

/-- Ending the current entry `e` preserves `ScanInv`. -/
theorem scanInv_end_entry {s : State} {keptRev rest : List Entry} {e : Entry}
    (h : ScanInv s keptRev (e :: rest))
    (ended : EndedEntry) (hid : ended.id = e.id) (hnotLand : ∀ c, ended.outcome ≠ .landed c)
    (hnotCan : ended.outcome ≠ .canceled)
    {v' : Verdicts}
    (hv_sub : ∀ by_ x, v' by_ x ≠ none → s.verdicts by_ x ≠ none ∧ e.cand.map (·.commit) ≠ some x)
    (hv_other : ∀ by_ x, e.cand.map (·.commit) ≠ some x → v' by_ x = s.verdicts by_ x) :
    ScanInv { s with verdicts := v', outcomes := s.outcomes ++ [ended] } keptRev rest := by
  obtain ⟨hinv, href, hkept⟩ := h
  let sOld := { s with wanted := keptRev.reverse ++ e :: rest }
  let sNew := { s with verdicts := v', outcomes := s.outcomes ++ [ended], wanted := keptRev.reverse ++ rest }
  have he_mem : e ∈ sOld.wanted := by simp [sOld]
  have hsub : ∀ x ∈ sNew.wanted, x ∈ sOld.wanted := by
    intro x hx; simp only [sNew, sOld, List.mem_append, List.mem_cons] at hx ⊢
    rcases hx with hx | hx <;> simp [hx]
  have hnd_old := hinv.wanted_ids_nodup
  simp only [List.map_append, List.map_cons] at hnd_old
  have hnd' := List.nodup_append.1 hnd_old
  have hnot_id : ∀ x ∈ sNew.wanted, x.id ≠ e.id := by
    intro x hx hEq
    simp only [sNew, List.mem_append] at hx
    rcases hx with hx | hx
    · exact hnd'.2.2 x.id (List.mem_map.2 ⟨x, hx, rfl⟩) e.id (by simp) hEq
    · exact (List.nodup_cons.1 hnd'.2.1).1 (List.mem_map.2 ⟨x, hx, hEq⟩)
  have hnd_new : (sNew.wanted.map (·.id)).Nodup := by
    simp only [sNew, List.map_append, List.nodup_append]
    exact ⟨hnd'.1, (List.nodup_cons.1 hnd'.2.1).2, fun a ha b hb =>
      hnd'.2.2 a ha b (List.mem_cons_of_mem _ hb)⟩
  have hinvNew : Inv sNew := {
    dbChain_nonempty := hinv.dbChain_nonempty
    ref_eq_or_cons := Or.inl href
    ref_strict_depth := hinv.ref_strict_depth
    ref_pending_valid := fun _ hcon => by
      have : sNew.refChain = sNew.dbChain := href
      rw [this] at hcon; have := congrArg List.length hcon; simp at this
    wanted_ids_lt := fun x hx => hinv.wanted_ids_lt x (hsub x hx)
    outcomes_ids_lt := fun o ho => by
      simp only [sNew, List.mem_append, List.mem_singleton] at ho
      rcases ho with ho | rfl
      · exact hinv.outcomes_ids_lt o ho
      · rw [hid]; exact hinv.wanted_ids_lt e he_mem
    wanted_ids_nodup := hnd_new
    outcomes_ids_nodup := by
      simp only [sNew, List.map_append, List.map_singleton, List.nodup_append]
      refine ⟨hinv.outcomes_ids_nodup, by simp, ?_⟩
      intro a ha b hb
      simp only [List.mem_singleton] at hb; subst hb
      obtain ⟨o, ho, rfl⟩ := List.mem_map.1 ha
      rw [hid]
      exact fun heq => hinv.wanted_outcomes_disjoint e he_mem o ho heq.symm
    wanted_outcomes_disjoint := fun x hx o ho => by
      simp only [sNew, List.mem_append, List.mem_singleton] at ho
      rcases ho with ho | rfl
      · exact hinv.wanted_outcomes_disjoint x (hsub x hx) o ho
      · rw [hid]; exact hnot_id x hx
    one_land_per_change := fun e1 h1 e2 h2 ch v1 v2 hk1 hk2 =>
      hinv.one_land_per_change e1 (hsub e1 h1) e2 (hsub e2 h2) ch v1 v2 hk1 hk2
    unique_active_kind := fun e1 h1 e2 h2 hk =>
      hinv.unique_active_kind e1 (hsub e1 h1) e2 (hsub e2 h2) hk
    active_land_newer_than_live := fun x hx ch v hxk l hl hnr hlc =>
      hinv.active_land_newer_than_live x (hsub x hx) ch v hxk l hl hnr hlc
    live_landings_unique := hinv.live_landings_unique
    landings_commit_nodup := hinv.landings_commit_nodup
    landings_on_dbChain := hinv.landings_on_dbChain
    active_cand_wf := fun x hx ec hxc => hinv.active_cand_wf x (hsub x hx) ec hxc
    db_cands_ended := fun c hc id' hid' =>
      let ⟨h1, h2⟩ := hinv.db_cands_ended c hc id' hid'
      ⟨fun x hx => h1 x (hsub x hx), h2⟩
    no_stale_cand_verdicts := fun by_ x hxc hv => by
      obtain ⟨hvOld, hneE⟩ := hv_sub by_ x hv
      rcases hinv.no_stale_cand_verdicts by_ x hxc hvOld with hdb | hact
      · exact Or.inl hdb
      · rcases isActiveCand_split.1 hact with he | hrest
        · exact absurd he hneE
        · exact Or.inr hrest
    canceled_not_on_ref := fun o ho hcan c hc => by
      simp only [sNew, List.mem_append, List.mem_singleton] at ho
      rcases ho with ho | rfl
      · exact hinv.canceled_not_on_ref o ho hcan c hc
      · exact absurd hcan hnotCan
    outcomes_landed_on_db := fun o ho c hc => by
      simp only [sNew, List.mem_append, List.mem_singleton] at ho
      rcases ho with ho | rfl
      · exact hinv.outcomes_landed_on_db o ho c hc
      · exact absurd hc (hnotLand c)
    active_targets_on_db := fun x hx => hinv.active_targets_on_db x (hsub x hx)
    reverted_on_dbChain := hinv.reverted_on_dbChain
    closed_no_active_land := fun ch hch x hx v =>
      hinv.closed_no_active_land ch hch x (hsub x hx) v
  }
  refine ⟨hinvNew, href, ?_⟩
  intro y hy
  obtain ⟨⟨cy, hcy⟩, hff, hap⟩ := hkept y hy
  have hy_new : y ∈ sNew.wanted := by simp [sNew, hy]
  have hy_ne_e : y.id ≠ e.id := hnot_id y hy_new
  have hcand_ne : e.cand.map (·.commit) ≠ some cy := by
    intro heq
    cases hec : e.cand with
    | none => simp [hec] at heq
    | some ec =>
      simp only [hec, Option.map_some, Option.some.injEq] at heq
      have hy_eq := hinv.active_cand_unique he_mem (hsub y hy_new) hec hcy heq
      exact hy_ne_e (by rw [hy_eq])
  have hv_eq : ∀ by_, entryEffVerdict v' by_ y = entryEffVerdict s.verdicts by_ y := by
    intro by_
    apply effVerdict_eq_of_eq
    · simp only [hcy, Option.map_some, Option.bind_some]
      exact hv_other by_ cy hcand_ne
    · cases hva : entryVersion y.kind with
      | none => rfl
      | some vc =>
        simp only [Option.bind_some]
        apply hv_other
        cases hec : e.cand with
        | none => simp
        | some ec =>
          obtain ⟨hmk, _⟩ := hinv.active_cand_wf e he_mem ec hec
          intro hEq
          simp only [Option.map_some, Option.some.injEq] at hEq
          have h1 := mkCand_isCand ec.base e.id e.kind
          rw [← hmk] at h1
          rw [hEq] at h1
          cases hk : y.kind <;> rw [hk] at hva <;> simp [entryVersion] at hva
          subst hva; simp [Commit.isCand] at h1
  refine ⟨⟨cy, hcy⟩, ?_, ?_⟩
  · have : firstFail sNew.required sNew.verdicts y = firstFail sOld.required sOld.verdicts y := by
      simp [sNew, sOld, firstFail, hv_eq]
    rw [this]; exact hff
  · have : allPass sNew.required sNew.verdicts y = allPass sOld.required sOld.verdicts y := by
      simp [sNew, sOld, allPass, hv_eq]
    rw [this]; exact hap

/-- Updating `e`'s candidate via `ensureCand` preserves `ScanInv`. -/
theorem scanInv_ensureCand {mf : MergeFn} {s : State} {keptRev rest : List Entry} {e : Entry}
    (h : ScanInv s keptRev (e :: rest)) :
    match ensureCand mf s e with
    | .ended ended v1 =>
      ScanInv { s with verdicts := v1, outcomes := s.outcomes ++ [ended] } keptRev rest
    | .ready e1 v1 =>
      e1.id = e.id ∧ e1.kind = e.kind ∧ e1.enqueuedAt = e.enqueuedAt ∧
      (∃ c, e1.cand = some { commit := c, base := dbMain s }) ∧
      ScanInv { s with verdicts := v1 } keptRev (e1 :: rest) := by
  obtain ⟨hinv, href, hkept⟩ := h
  let sOld := { s with wanted := keptRev.reverse ++ e :: rest }
  have he_mem : e ∈ sOld.wanted := by simp [sOld]
  have hbuild : ∀ (v1 : Verdicts)
      (hv_sub : ∀ by_ x, v1 by_ x ≠ none → s.verdicts by_ x ≠ none ∧ e.cand.map (·.commit) ≠ some x)
      (hv_other : ∀ by_ x, e.cand.map (·.commit) ≠ some x → v1 by_ x = s.verdicts by_ x),
      match buildNewCand mf s e v1 with
      | .ended ended v' =>
        ScanInv { s with verdicts := v', outcomes := s.outcomes ++ [ended] } keptRev rest
      | .ready e1 v' =>
        e1.id = e.id ∧ e1.kind = e.kind ∧ e1.enqueuedAt = e.enqueuedAt ∧
        (∃ c, e1.cand = some { commit := c, base := dbMain s }) ∧
        ScanInv { s with verdicts := v' } keptRev (e1 :: rest) := by
    intro v1 hv_sub hv_other
    unfold buildNewCand
    dsimp only
    cases hrev : isAlreadyReverted s e.kind
    · simp only [Bool.false_eq_true, ite_false]
      cases mf (dbMain s) e.kind with
      | conflict =>
        exact scanInv_end_entry ⟨hinv, href, hkept⟩ _ rfl (by simp) (by simp) hv_sub hv_other
      | noop =>
        exact scanInv_end_entry ⟨hinv, href, hkept⟩ _ rfl (by simp) (by simp) hv_sub hv_other
      | ok =>
        let cNew := mkCand (dbMain s) e.id e.kind
        let e1 : Entry := { e with cand := some { commit := cNew, base := dbMain s } }
        let sNew := { s with verdicts := v1, wanted := keptRev.reverse ++ e1 :: rest }
        refine ⟨rfl, rfl, rfl, ⟨cNew, rfl⟩, ?_⟩
        have hmap_id : sNew.wanted.map (·.id) = sOld.wanted.map (·.id) := by
          simp [sNew, sOld, e1]
        have hmem_iff : ∀ x, x ∈ sNew.wanted ↔ (x ∈ keptRev.reverse ∨ x = e1 ∨ x ∈ rest) := by
          intro x; simp [sNew]
        have hsub_other : ∀ x, (x ∈ keptRev.reverse ∨ x ∈ rest) → x ∈ sOld.wanted := by
          intro x hx; simp only [sOld, List.mem_append, List.mem_cons]; rcases hx with hx | hx <;> simp [hx]
        have hnd_old := hinv.wanted_ids_nodup
        simp only [List.map_append, List.map_cons] at hnd_old
        have hnd' := List.nodup_append.1 hnd_old
        have hnot_id : ∀ x, (x ∈ keptRev.reverse ∨ x ∈ rest) → x.id ≠ e.id := by
          intro x hx hEq
          rcases hx with hx | hx
          · exact hnd'.2.2 x.id (List.mem_map.2 ⟨x, hx, rfl⟩) e.id (by simp) hEq
          · exact (List.nodup_cons.1 hnd'.2.1).1 (List.mem_map.2 ⟨x, hx, hEq⟩)
        have hdb_head : dbMain s ∈ s.dbChain := by
          cases hdb : s.dbChain with
          | nil => exact absurd hdb hinv.dbChain_nonempty
          | cons m ms => simp [dbMain, chainHead, hdb]
        have hinvNew : Inv sNew := {
          dbChain_nonempty := hinv.dbChain_nonempty
          ref_eq_or_cons := Or.inl href
          ref_strict_depth := hinv.ref_strict_depth
          ref_pending_valid := fun _ hcon => by
            have : sNew.refChain = sNew.dbChain := href
            rw [this] at hcon; have := congrArg List.length hcon; simp at this
          wanted_ids_lt := fun x hx => by
            rcases (hmem_iff x).1 hx with hx | rfl | hx
            · exact hinv.wanted_ids_lt x (hsub_other x (Or.inl hx))
            · exact hinv.wanted_ids_lt e he_mem
            · exact hinv.wanted_ids_lt x (hsub_other x (Or.inr hx))
          outcomes_ids_lt := hinv.outcomes_ids_lt
          wanted_ids_nodup := by rw [hmap_id]; exact hinv.wanted_ids_nodup
          outcomes_ids_nodup := hinv.outcomes_ids_nodup
          wanted_outcomes_disjoint := fun x hx o ho => by
            rcases (hmem_iff x).1 hx with hx | rfl | hx
            · exact hinv.wanted_outcomes_disjoint x (hsub_other x (Or.inl hx)) o ho
            · exact hinv.wanted_outcomes_disjoint e he_mem o ho
            · exact hinv.wanted_outcomes_disjoint x (hsub_other x (Or.inr hx)) o ho
          one_land_per_change := fun x1 h1 x2 h2 ch va vb hk1 hk2 => by
            have m1 : ∃ y1 ∈ sOld.wanted, y1.id = x1.id ∧ y1.kind = x1.kind := by
              rcases (hmem_iff x1).1 h1 with h1 | rfl | h1
              · exact ⟨x1, hsub_other x1 (Or.inl h1), rfl, rfl⟩
              · exact ⟨e, he_mem, rfl, rfl⟩
              · exact ⟨x1, hsub_other x1 (Or.inr h1), rfl, rfl⟩
            have m2 : ∃ y2 ∈ sOld.wanted, y2.id = x2.id ∧ y2.kind = x2.kind := by
              rcases (hmem_iff x2).1 h2 with h2 | rfl | h2
              · exact ⟨x2, hsub_other x2 (Or.inl h2), rfl, rfl⟩
              · exact ⟨e, he_mem, rfl, rfl⟩
              · exact ⟨x2, hsub_other x2 (Or.inr h2), rfl, rfl⟩
            obtain ⟨y1, hy1, hi1, hky1⟩ := m1
            obtain ⟨y2, hy2, hi2, hky2⟩ := m2
            rw [← hi1, ← hi2]
            exact hinv.one_land_per_change y1 hy1 y2 hy2 ch va vb (hky1.trans hk1) (hky2.trans hk2)
          unique_active_kind := fun x1 h1 x2 h2 hk => by
            have m1 : ∃ y1 ∈ sOld.wanted, y1.id = x1.id ∧ y1.kind = x1.kind := by
              rcases (hmem_iff x1).1 h1 with h1 | rfl | h1
              · exact ⟨x1, hsub_other x1 (Or.inl h1), rfl, rfl⟩
              · exact ⟨e, he_mem, rfl, rfl⟩
              · exact ⟨x1, hsub_other x1 (Or.inr h1), rfl, rfl⟩
            have m2 : ∃ y2 ∈ sOld.wanted, y2.id = x2.id ∧ y2.kind = x2.kind := by
              rcases (hmem_iff x2).1 h2 with h2 | rfl | h2
              · exact ⟨x2, hsub_other x2 (Or.inl h2), rfl, rfl⟩
              · exact ⟨e, he_mem, rfl, rfl⟩
              · exact ⟨x2, hsub_other x2 (Or.inr h2), rfl, rfl⟩
            obtain ⟨y1, hy1, hi1, hky1⟩ := m1
            obtain ⟨y2, hy2, hi2, hky2⟩ := m2
            rw [← hi1, ← hi2]
            exact hinv.unique_active_kind y1 hy1 y2 hy2 (by rw [hky1, hky2, hk])
          active_land_newer_than_live := fun x hx ch v hxk l hl hnr hlc => by
            rcases (hmem_iff x).1 hx with hx | rfl | hx
            · exact hinv.active_land_newer_than_live x (hsub_other x (Or.inl hx)) ch v hxk l hl hnr hlc
            · exact hinv.active_land_newer_than_live e he_mem ch v hxk l hl hnr hlc
            · exact hinv.active_land_newer_than_live x (hsub_other x (Or.inr hx)) ch v hxk l hl hnr hlc
          live_landings_unique := hinv.live_landings_unique
          landings_commit_nodup := hinv.landings_commit_nodup
          landings_on_dbChain := hinv.landings_on_dbChain
          active_cand_wf := fun x hx ec hxc => by
            rcases (hmem_iff x).1 hx with hx | rfl | hx
            · exact hinv.active_cand_wf x (hsub_other x (Or.inl hx)) ec hxc
            · simp only [e1, Option.some.injEq] at hxc; subst hxc
              exact ⟨rfl, hdb_head⟩
            · exact hinv.active_cand_wf x (hsub_other x (Or.inr hx)) ec hxc
          db_cands_ended := fun c hc id' hid' =>
            let ⟨h1, h2⟩ := hinv.db_cands_ended c hc id' hid'
            ⟨fun x hx => by
              rcases (hmem_iff x).1 hx with hx | rfl | hx
              · exact h1 x (hsub_other x (Or.inl hx))
              · exact h1 e he_mem
              · exact h1 x (hsub_other x (Or.inr hx)), h2⟩
          no_stale_cand_verdicts := fun by_ x hxc hv => by
            obtain ⟨hvOld, hneE⟩ := hv_sub by_ x hv
            rcases hinv.no_stale_cand_verdicts by_ x hxc hvOld with hdb | hact
            · exact Or.inl hdb
            · rcases isActiveCand_split.1 hact with he | hrest
              · exact absurd he hneE
              · exact Or.inr (isActiveCand_split.2 (Or.inr hrest))
          canceled_not_on_ref := hinv.canceled_not_on_ref
          outcomes_landed_on_db := hinv.outcomes_landed_on_db
          active_targets_on_db := fun x hx => by
            rcases (hmem_iff x).1 hx with hx | rfl | hx
            · exact hinv.active_targets_on_db x (hsub_other x (Or.inl hx))
            · exact hinv.active_targets_on_db e he_mem
            · exact hinv.active_targets_on_db x (hsub_other x (Or.inr hx))
          reverted_on_dbChain := hinv.reverted_on_dbChain
          closed_no_active_land := fun ch hch x hx v => by
            rcases (hmem_iff x).1 hx with hx | rfl | hx
            · exact hinv.closed_no_active_land ch hch x (hsub_other x (Or.inl hx)) v
            · exact hinv.closed_no_active_land ch hch e he_mem v
            · exact hinv.closed_no_active_land ch hch x (hsub_other x (Or.inr hx)) v
        }
        refine ⟨hinvNew, href, ?_⟩
        intro y hy
        obtain ⟨⟨cy, hcy⟩, hff, hap⟩ := hkept y hy
        have hy_ne_e : y.id ≠ e.id := hnot_id y (Or.inl (List.mem_reverse.2 hy))
        have hcand_ne : e.cand.map (·.commit) ≠ some cy := by
          intro heq
          cases hec : e.cand with
          | none => simp [hec] at heq
          | some ec =>
            simp only [hec, Option.map_some, Option.some.injEq] at heq
            have hy_eq := hinv.active_cand_unique he_mem (hsub_other y (Or.inl (List.mem_reverse.2 hy))) hec hcy heq
            exact hy_ne_e (by rw [hy_eq])
        have hv_eq : ∀ by_, entryEffVerdict v1 by_ y = entryEffVerdict s.verdicts by_ y := by
          intro by_
          apply effVerdict_eq_of_eq
          · simp only [hcy, Option.map_some, Option.bind_some]
            exact hv_other by_ cy hcand_ne
          · cases hva : entryVersion y.kind with
            | none => rfl
            | some vc =>
              simp only [Option.bind_some]
              apply hv_other
              cases hec : e.cand with
              | none => simp
              | some ec =>
                obtain ⟨hmk, _⟩ := hinv.active_cand_wf e he_mem ec hec
                intro hEq
                simp only [Option.map_some, Option.some.injEq] at hEq
                have h1 := mkCand_isCand ec.base e.id e.kind
                rw [← hmk, hEq] at h1
                cases hk : y.kind <;> rw [hk] at hva <;> simp [entryVersion] at hva
                subst hva; simp [Commit.isCand] at h1
        refine ⟨⟨cy, hcy⟩, ?_, ?_⟩
        · have : firstFail sNew.required sNew.verdicts y = firstFail sOld.required sOld.verdicts y := by
            simp [sNew, sOld, firstFail, hv_eq]
          rw [this]; exact hff
        · have : allPass sNew.required sNew.verdicts y = allPass sOld.required sOld.verdicts y := by
            simp [sNew, sOld, allPass, hv_eq]
          rw [this]; exact hap
    · simp only [↓reduceIte]
      exact scanInv_end_entry ⟨hinv, href, hkept⟩ _ rfl (by simp) (by simp) hv_sub hv_other
  unfold ensureCand
  cases hec : e.cand with
  | none =>
    exact hbuild s.verdicts (fun _ _ hv => ⟨hv, by simp [hec]⟩) (fun _ _ _ => rfl)
  | some ec =>
    dsimp only
    cases hbase : (ec.base == dbMain s)
    · simp only [Bool.false_eq_true, ite_false]
      exact hbuild (delCommitVerdicts s.verdicts ec.commit)
        (fun by_ x hv => by
          by_cases hx : x = ec.commit
          · subst hx; simp [delCommitVerdicts] at hv
          · rw [delCommitVerdicts_ne _ _ _ _ hx] at hv
            refine ⟨hv, ?_⟩
            intro hEq; rw [hec] at hEq; simp only [Option.map_some, Option.some.injEq] at hEq
            exact hx hEq.symm)
        (fun by_ x hne => by
          have hx : x ≠ ec.commit := fun heq => hne (by rw [hec, heq]; rfl)
          exact delCommitVerdicts_ne _ _ _ _ hx)
    · simp only [↓reduceIte]
      have hbeq : ec.base = dbMain s := beq_iff_eq.1 hbase
      cases ec with
      | mk cc cb =>
        dsimp only at hbeq
        exact ⟨trivial, trivial, trivial, ⟨cc, by rw [hec, hbeq]⟩, ⟨hinv, href, hkept⟩⟩

/-- `passScan` preserves `Inv`, produces `Quiescent` on `.done`, produces a valid crashed landing
on `.landed` (with `wanted.length ≤` input), and keeps `dbChain`, `landings`, `reverted`,
`required`, and `nextId` unchanged. -/
theorem passScan_inv (mf : MergeFn) :
    ∀ (rem keptRev : List Entry) (s : State),
      ScanInv s keptRev rem →
      match passScan mf s keptRev rem with
      | .done s' =>
        Inv s' ∧ Quiescent s' ∧
        s'.dbChain = s.dbChain ∧ s'.landings = s.landings ∧ s'.reverted = s.reverted ∧
        s'.required = s.required ∧ s'.nextId = s.nextId ∧
        s'.wanted.length ≤ keptRev.length + rem.length
      | .landed sCrashed cand =>
        Inv sCrashed ∧ sCrashed.refChain = cand :: sCrashed.dbChain ∧ cand.isCand = true ∧
        sCrashed.dbChain = s.dbChain ∧ sCrashed.landings = s.landings ∧
        sCrashed.reverted = s.reverted ∧ sCrashed.required = s.required ∧
        sCrashed.nextId = s.nextId ∧
        sCrashed.wanted.length ≤ keptRev.length + rem.length
  | [], keptRev, s, h => by
    simp only [ScanInv, List.append_nil] at h
    obtain ⟨hinv, href, hkept⟩ := h
    dsimp only [passScan]
    exact ⟨hinv, ⟨href, fun e he => hkept e (List.mem_reverse.1 he)⟩, rfl, rfl, rfl, rfl, rfl, by simp⟩
  | e :: rest, keptRev, s, h => by
    have hs1 := scanInv_ensureCand (mf := mf) h
    dsimp only [passScan]
    cases he1 : ensureCand mf s e with
    | ended ended v1 =>
      rw [he1] at hs1
      dsimp only
      have ih := passScan_inv mf rest keptRev { s with verdicts := v1, outcomes := s.outcomes ++ [ended] } hs1
      cases hres : passScan mf { s with verdicts := v1, outcomes := s.outcomes ++ [ended] } keptRev rest <;>
        (rw [hres] at ih; dsimp only)
      · obtain ⟨a, b, c, d, f, g, i, hlen⟩ := ih
        exact ⟨a, b, c, d, f, g, i, by simp at hlen ⊢; omega⟩
      · obtain ⟨a, b, c, d, f, g, i, j, hlen⟩ := ih
        exact ⟨a, b, c, d, f, g, i, j, by simp at hlen ⊢; omega⟩
    | ready e1 v1 =>
      rw [he1] at hs1
      dsimp only
      obtain ⟨_, _, _, ⟨cand1, hcand1⟩, hsc1⟩ := hs1
      cases hff : firstFail s.required v1 e1 with
      | some by_ =>
        dsimp only
        let endedHook : EndedEntry := {
          id := e1.id, kind := e1.kind, enqueuedAt := e1.enqueuedAt,
          mainAt := dbMain s, cand := e1.cand, outcome := .rejected (.hook by_)
        }
        have hv_sub : ∀ b x, delOptCandVerdicts v1 (e1.cand.map (·.commit)) b x ≠ none →
            v1 b x ≠ none ∧ e1.cand.map (·.commit) ≠ some x := by
          intro b x hv
          by_cases hx : e1.cand.map (·.commit) = some x
          · rw [hx] at hv; simp [delOptCandVerdicts, delCommitVerdicts] at hv
          · rw [delOptCandVerdicts_ne _ _ _ _ hx] at hv; exact ⟨hv, hx⟩
        have hv_other : ∀ b x, e1.cand.map (·.commit) ≠ some x →
            delOptCandVerdicts v1 (e1.cand.map (·.commit)) b x = v1 b x :=
          fun b x hx => delOptCandVerdicts_ne _ _ _ _ hx
        have hsc2 := scanInv_end_entry hsc1 endedHook rfl (by simp [endedHook]) (by simp [endedHook]) hv_sub hv_other
        have ih := passScan_inv mf rest keptRev
          { { s with verdicts := v1 } with
            verdicts := delOptCandVerdicts v1 (e1.cand.map (·.commit)),
            outcomes := s.outcomes ++ [endedHook] } hsc2
        cases hres : passScan mf
          { { s with verdicts := v1 } with
            verdicts := delOptCandVerdicts v1 (e1.cand.map (·.commit)),
            outcomes := s.outcomes ++ [endedHook] } keptRev rest <;>
          (rw [hres] at ih; dsimp only)
        · obtain ⟨a, b, c, d, f, g, i, hlen⟩ := ih
          exact ⟨a, b, c, d, f, g, i, by simp at hlen ⊢; omega⟩
        · obtain ⟨a, b, c, d, f, g, i, j, hlen⟩ := ih
          exact ⟨a, b, c, d, f, g, i, j, by simp at hlen ⊢; omega⟩
      | none =>
        dsimp only
        cases hap : allPass s.required v1 e1
        · simp only [Bool.false_eq_true, ite_false]
          obtain ⟨hinv1, href1, hkept1⟩ := hsc1
          have hsc_next : ScanInv { s with verdicts := v1 } (e1 :: keptRev) rest := by
            have hw_eq : (e1 :: keptRev).reverse ++ rest = keptRev.reverse ++ e1 :: rest := by
              simp [List.reverse_cons, List.append_assoc]
            refine ⟨by dsimp only [ScanInv]; rw [hw_eq]; exact hinv1, href1, ?_⟩
            intro y hy
            simp only [List.mem_cons] at hy
            rcases hy with rfl | hy
            · exact ⟨⟨cand1, hcand1⟩, hff, hap⟩
            · simpa [hw_eq] using hkept1 y hy
          have ih := passScan_inv mf rest (e1 :: keptRev) { s with verdicts := v1 } hsc_next
          cases hres : passScan mf { s with verdicts := v1 } (e1 :: keptRev) rest <;>
            (rw [hres] at ih; dsimp only)
          · obtain ⟨a, b, c, d, f, g, i, hlen⟩ := ih
            exact ⟨a, b, c, d, f, g, i, by simp at hlen ⊢; omega⟩
          · obtain ⟨a, b, c, d, f, g, i, j, hlen⟩ := ih
            exact ⟨a, b, c, d, f, g, i, j, by simp at hlen ⊢; omega⟩
        · simp only [ite_true]
          rw [hcand1]
          dsimp only
          obtain ⟨hinv1, href1, _⟩ := hsc1
          have href1' : s.refChain = s.dbChain := href1
          let sBefore := { s with verdicts := v1, wanted := keptRev.reverse ++ e1 :: rest }
          let sCr := { sBefore with refChain := cand1 :: sBefore.refChain }
          have he1_mem : e1 ∈ sBefore.wanted := by simp [sBefore]
          obtain ⟨hmk, _⟩ := hinv1.active_cand_wf e1 he1_mem _ hcand1
          dsimp only at hmk
          have hpar : commitParent cand1 = some (dbMain sBefore) := by
            rw [hmk, mkCand_parent]; rfl
          have hdep : commitDepth cand1 = commitDepth (dbMain sBefore) + 1 := by
            rw [hmk, mkCand_depth]; rfl
          have htr : commitTrailer cand1 = some e1.kind := by
            rw [hmk, mkCand_trailer]
          have hisC : cand1.isCand = true := by rw [hmk, mkCand_isCand]
          have hcr_ref : sCr.refChain = cand1 :: sCr.dbChain := by simp [sCr, sBefore, href1']
          have hcr_inv : Inv sCr := {
            dbChain_nonempty := hinv1.dbChain_nonempty
            ref_eq_or_cons := Or.inr ⟨cand1, hcr_ref⟩
            ref_strict_depth := by
              rw [hcr_ref]
              exact strictDepth_cons_of_parent hinv1.dbChain_nonempty hinv1.db_strict_depth hdep
            ref_pending_valid := fun c' hc' => by
              rw [hcr_ref] at hc'
              cases hc'
              exact ⟨hpar, Or.inr ⟨e1, he1_mem, htr, hcand1⟩⟩
            wanted_ids_lt := hinv1.wanted_ids_lt
            outcomes_ids_lt := hinv1.outcomes_ids_lt
            wanted_ids_nodup := hinv1.wanted_ids_nodup
            outcomes_ids_nodup := hinv1.outcomes_ids_nodup
            wanted_outcomes_disjoint := hinv1.wanted_outcomes_disjoint
            one_land_per_change := hinv1.one_land_per_change
            unique_active_kind := hinv1.unique_active_kind
            active_land_newer_than_live := hinv1.active_land_newer_than_live
            live_landings_unique := hinv1.live_landings_unique
            landings_commit_nodup := hinv1.landings_commit_nodup
            landings_on_dbChain := hinv1.landings_on_dbChain
            active_cand_wf := hinv1.active_cand_wf
            db_cands_ended := hinv1.db_cands_ended
            no_stale_cand_verdicts := hinv1.no_stale_cand_verdicts
            canceled_not_on_ref := fun o ho hcan c' hc' => by
              rw [hcr_ref, List.mem_cons] at hc'
              rcases hc' with rfl | hc'
              · rw [hmk, mkCand_entryId]
                intro hEq; injection hEq with hEq
                exact hinv1.wanted_outcomes_disjoint e1 he1_mem o ho hEq
              · exact hinv1.canceled_not_on_ref o ho hcan c' (href1'.symm ▸ hc')
            outcomes_landed_on_db := hinv1.outcomes_landed_on_db
            active_targets_on_db := hinv1.active_targets_on_db
            reverted_on_dbChain := hinv1.reverted_on_dbChain
            closed_no_active_land := hinv1.closed_no_active_land
          }
          exact ⟨hcr_inv, hcr_ref, hisC, rfl, rfl, rfl, rfl, rfl, by simp⟩

end QueueV3
