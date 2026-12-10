import AigitFormal.QueueV3.Idem
import AigitFormal.QueueV3.IdemVerdict
import AigitFormal.QueueV3.IdemDirty

/-!
# QueueV3 `enqueue` idempotency, crash-retry, and unified Property 5 theorems

Proves `enqueue_idemp`, `enqueue_crash_retry`, and the unified theorems `step_idemp` and
`stepCrash_retry` covering every write (`enqueue`, `cancel`, `cancelChange`, `verdict`,
`advance`, `reconcile`, `setChecks`) and every crash point (`passAt`, `passBeforeAt`,
`advanceRef`).
-/

namespace QueueV3

/-! ## `enqueue` idempotency and crash-retry -/

theorem enqueue_idemp (mf : MergeFn) {s : State} (h : Inv s) (req : EnqReq) (at_ : Nat) :
    step mf (step mf s (.enqueue req at_)) (.enqueue req at_) = step mf s (.enqueue req at_) := by
  obtain ⟨h1, href1⟩ := reconcile_inv mf h
  obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
  let s1 := pass mf (reconcile mf s)
  change Inv s1 at h2; change Quiescent s1 at hq2
  let s2 := mutateEnqueue req at_ s1
  obtain ⟨h3, href3⟩ := mutateEnqueue_inv req at_ h2 hq2.1
  change Inv s2 at h3; change s2.refChain = s2.dbChain at href3
  let s' := pass mf s2
  obtain ⟨h', hq'⟩ := pass_inv mf h3 href3
  change Inv s' at h'; change Quiescent s' at hq'
  change pass mf (mutateEnqueue req at_ (pass mf (reconcile mf s'))) = s'
  rw [reconcile_eq_of_eq mf hq'.1, pass_of_quiescent mf hq']
  -- Helper: show `mutateEnqueue req at_ s' = s'`, then `pass_of_quiescent mf hq'` finishes.
  suffices hmut : mutateEnqueue req at_ s' = s' by rw [hmut, pass_of_quiescent mf hq']
  -- Helper for when `s2 = s1`: `s' = s1`, so `mutateEnqueue req at_ s1 = s1`.
  have hnoop_case : s2 = s1 → mutateEnqueue req at_ s' = s' := by
    intro heq
    have hs'eq : s' = s1 := by simp only [s', heq]; exact pass_of_quiescent mf hq2
    rw [hs'eq]; exact heq
  -- Helper: when `s2` was obtained by appending fresh `e` (`id = s1.nextId`) to `s1.wanted`,
  -- all prefix entries are quiescent and `mkCand (dbMain s2) e.id e.kind` is fresh.
  have happend_fresh : ∀ k,
      let e : Entry := { id := s1.nextId, kind := k, enqueuedAt := at_, cand := none }
      let sA : State := { s1 with wanted := s1.wanted ++ [e], nextId := s1.nextId + 1 }
      (∀ x ∈ s1.wanted, QuiescentEntry sA x) ∧
      (∀ by_, sA.verdicts by_ (mkCand (dbMain sA) e.id e.kind) = none) := by
    intro k e sA
    refine ⟨hq2.2, ?_⟩
    intro by_
    apply h2.fresh_cand_no_verdict (id := s1.nextId) (k := k)
    cases ha : isActiveCand s1 (mkCand (dbMain s1) s1.nextId k)
    · rfl
    · exfalso
      obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 ha
      cases hycand : y.cand with
      | none => rw [hycand] at hyc; simp at hyc
      | some yc =>
        rw [hycand] at hyc; simp only [Option.map_some, beq_iff_eq, Option.some.injEq] at hyc
        obtain ⟨hmk, _⟩ := h2.active_cand_wf y hy yc hycand
        rw [hmk] at hyc
        obtain ⟨_, hid, _⟩ := mkCand_inj hyc
        have hlt := h2.wanted_ids_lt y hy
        exact Nat.ne_of_lt hlt hid
  -- Helper for Case 4 (entry `e` landed `cand` during `pass`): prove `mutateEnqueue req at_ s' = s'`
  have hlanded_noop : ∀ {pfx sfx : List Entry} {e : Entry}
      (hs2_db : s2.dbChain = s1.dbChain)
      (hw : s2.wanted = pfx ++ e :: sfx) (hec : e.cand = none)
      (hreqK : match req with
        | .land c v => e.kind = .land c v
        | .revert l => e.kind = .revert l
        | .rollback to exp => e.kind = .rollback to exp ∧ dbMain s1 = exp),
      let cand := mkCand (dbMain s2) e.id e.kind
      let e1 := { e with cand := some { commit := cand, base := dbMain s2 } }
      let sCr := { s2 with refChain := cand :: s2.refChain, wanted := pfx ++ e1 :: sfx }
      s' = pass mf (applyCommitToDb sCr cand) →
      mutateEnqueue req at_ s' = s' := by
    intro pfx sfx e hs2_db hw hec hreqK cand e1 sCr hs'eq
    have hcr_ref : sCr.refChain = cand :: sCr.dbChain := by simp [sCr, href3]
    have he1_mem : e1 ∈ sCr.wanted := by simp [sCr]
    have hcr_inv : Inv sCr := by
      have hsc : ScanInv s2 [] s2.wanted := ⟨h3, href3, by simp⟩
      have hdb_head : dbMain s2 ∈ s2.dbChain := by
        cases hdb : s2.dbChain with
        | nil => exact absurd hdb h3.dbChain_nonempty
        | cons m ms => simp [dbMain, chainHead, hdb]
      have hmap : sCr.wanted.map (·.id) = s2.wanted.map (·.id) := by simp [sCr, hw, e1]
      have hsubO : ∀ x, (x ∈ pfx ∨ x ∈ sfx) → x ∈ s2.wanted := by
        intro x hx; rw [hw]; simp only [List.mem_append, List.mem_cons]; rcases hx with hx | hx <;> simp [hx]
      have he_mem : e ∈ s2.wanted := by rw [hw]; simp
      exact {
        dbChain_nonempty := h3.dbChain_nonempty
        ref_eq_or_cons := Or.inr ⟨cand, hcr_ref⟩
        ref_strict_depth := by
          rw [hcr_ref]
          exact strictDepth_cons_of_parent h3.dbChain_nonempty h3.db_strict_depth (mkCand_depth _ _ _)
        ref_pending_valid := fun c' hc' => by
          rw [hcr_ref] at hc'; cases hc'
          exact ⟨mkCand_parent _ _ _, Or.inr ⟨e1, he1_mem, mkCand_trailer _ _ _, rfl⟩⟩
        wanted_ids_lt := fun x hx => by
          simp only [sCr, List.mem_append, List.mem_cons] at hx
          rcases hx with hx | rfl | hx
          · exact h3.wanted_ids_lt x (hsubO x (Or.inl hx))
          · exact h3.wanted_ids_lt e he_mem
          · exact h3.wanted_ids_lt x (hsubO x (Or.inr hx))
        outcomes_ids_lt := h3.outcomes_ids_lt
        wanted_ids_nodup := by rw [hmap]; exact h3.wanted_ids_nodup
        outcomes_ids_nodup := h3.outcomes_ids_nodup
        wanted_outcomes_disjoint := fun x hx o ho => by
          simp only [sCr, List.mem_append, List.mem_cons] at hx
          rcases hx with hx | rfl | hx
          · exact h3.wanted_outcomes_disjoint x (hsubO x (Or.inl hx)) o ho
          · exact h3.wanted_outcomes_disjoint e he_mem o ho
          · exact h3.wanted_outcomes_disjoint x (hsubO x (Or.inr hx)) o ho
        one_land_per_change := fun x1 h1 x2 h2 ch va vb hk1 hk2 => by
          have m1 : ∃ y1 ∈ s2.wanted, y1.id = x1.id ∧ y1.kind = x1.kind := by
            simp only [sCr, List.mem_append, List.mem_cons] at h1
            rcases h1 with h1 | rfl | h1
            · exact ⟨x1, hsubO x1 (Or.inl h1), rfl, rfl⟩
            · exact ⟨e, he_mem, rfl, rfl⟩
            · exact ⟨x1, hsubO x1 (Or.inr h1), rfl, rfl⟩
          have m2 : ∃ y2 ∈ s2.wanted, y2.id = x2.id ∧ y2.kind = x2.kind := by
            simp only [sCr, List.mem_append, List.mem_cons] at h2
            rcases h2 with h2 | rfl | h2
            · exact ⟨x2, hsubO x2 (Or.inl h2), rfl, rfl⟩
            · exact ⟨e, he_mem, rfl, rfl⟩
            · exact ⟨x2, hsubO x2 (Or.inr h2), rfl, rfl⟩
          obtain ⟨y1, hy1, hi1, hk1'⟩ := m1
          obtain ⟨y2, hy2, hi2, hk2'⟩ := m2
          rw [← hi1, ← hi2]
          exact h3.one_land_per_change y1 hy1 y2 hy2 ch va vb (hk1'.trans hk1) (hk2'.trans hk2)
        unique_active_kind := fun x1 h1 x2 h2 hk => by
          have m1 : ∃ y1 ∈ s2.wanted, y1.id = x1.id ∧ y1.kind = x1.kind := by
            simp only [sCr, List.mem_append, List.mem_cons] at h1
            rcases h1 with h1 | rfl | h1
            · exact ⟨x1, hsubO x1 (Or.inl h1), rfl, rfl⟩
            · exact ⟨e, he_mem, rfl, rfl⟩
            · exact ⟨x1, hsubO x1 (Or.inr h1), rfl, rfl⟩
          have m2 : ∃ y2 ∈ s2.wanted, y2.id = x2.id ∧ y2.kind = x2.kind := by
            simp only [sCr, List.mem_append, List.mem_cons] at h2
            rcases h2 with h2 | rfl | h2
            · exact ⟨x2, hsubO x2 (Or.inl h2), rfl, rfl⟩
            · exact ⟨e, he_mem, rfl, rfl⟩
            · exact ⟨x2, hsubO x2 (Or.inr h2), rfl, rfl⟩
          obtain ⟨y1, hy1, hi1, hk1'⟩ := m1
          obtain ⟨y2, hy2, hi2, hk2'⟩ := m2
          rw [← hi1, ← hi2]
          exact h3.unique_active_kind y1 hy1 y2 hy2 (by rw [hk1', hk2', hk])
        active_land_newer_than_live := fun x hx ch vx hxk l hl hnr hlc => by
          simp only [sCr, List.mem_append, List.mem_cons] at hx
          rcases hx with hx | rfl | hx
          · exact h3.active_land_newer_than_live x (hsubO x (Or.inl hx)) ch vx hxk l hl hnr hlc
          · exact h3.active_land_newer_than_live e he_mem ch vx hxk l hl hnr hlc
          · exact h3.active_land_newer_than_live x (hsubO x (Or.inr hx)) ch vx hxk l hl hnr hlc
        live_landings_unique := h3.live_landings_unique
        landings_commit_nodup := h3.landings_commit_nodup
        landings_on_dbChain := h3.landings_on_dbChain
        active_cand_wf := fun x hx ec hxc => by
          simp only [sCr, List.mem_append, List.mem_cons] at hx
          rcases hx with hx | rfl | hx
          · exact h3.active_cand_wf x (hsubO x (Or.inl hx)) ec hxc
          · simp only [e1, Option.some.injEq] at hxc; subst hxc; exact ⟨rfl, hdb_head⟩
          · exact h3.active_cand_wf x (hsubO x (Or.inr hx)) ec hxc
        db_cands_ended := fun c' hc id' hid' =>
          let ⟨ha, hb⟩ := h3.db_cands_ended c' hc id' hid'
          ⟨fun x hx => by
            simp only [sCr, List.mem_append, List.mem_cons] at hx
            rcases hx with hx | rfl | hx
            · exact ha x (hsubO x (Or.inl hx))
            · exact ha e he_mem
            · exact ha x (hsubO x (Or.inr hx)), hb⟩
        no_stale_cand_verdicts := fun by_ x hxc hv => by
          rcases h3.no_stale_cand_verdicts by_ x hxc hv with hdb | hact
          · exact Or.inl hdb
          · right
            obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 hact
            rw [hw] at hy; simp only [List.mem_append, List.mem_cons] at hy
            rcases hy with hy | rfl | hy
            · exact List.any_eq_true.2 ⟨y, by simp [sCr, hy], hyc⟩
            · simp [hec] at hyc
            · exact List.any_eq_true.2 ⟨y, by simp [sCr, hy], hyc⟩
        canceled_not_on_ref := fun o ho hcan c' hc' => by
          rw [hcr_ref, List.mem_cons] at hc'
          rcases hc' with rfl | hc'
          · rw [mkCand_entryId]; intro hEq; injection hEq with hEq
            exact h3.wanted_outcomes_disjoint e he_mem o ho hEq
          · exact h3.canceled_not_on_ref o ho hcan c' (href3.symm ▸ hc')
        outcomes_landed_on_db := h3.outcomes_landed_on_db
        active_targets_on_db := fun x hx => by
          simp only [sCr, List.mem_append, List.mem_cons] at hx
          rcases hx with hx | rfl | hx
          · exact h3.active_targets_on_db x (hsubO x (Or.inl hx))
          · exact h3.active_targets_on_db e he_mem
          · exact h3.active_targets_on_db x (hsubO x (Or.inr hx))
        reverted_on_dbChain := h3.reverted_on_dbChain
        closed_no_active_land := fun ch hch x hx vx => by
          simp only [sCr, List.mem_append, List.mem_cons] at hx
          rcases hx with hx | rfl | hx
          · exact h3.closed_no_active_land ch hch x (hsubO x (Or.inl hx)) vx
          · exact h3.closed_no_active_land ch hch e he_mem vx
          · exact h3.closed_no_active_land ch hch x (hsubO x (Or.inr hx)) vx
      }
    obtain ⟨hdb_inv, hdb_ref⟩ := hcr_inv.applyCommitToDb_cons hcr_ref
    have hm_after : Mono (applyCommitToDb sCr cand) s' := by
      rw [hs'eq]
      exact passFuel_mono mf ((applyCommitToDb sCr cand).wanted.length + 1) (applyCommitToDb sCr cand)
    cases req with
    | land c v =>
      dsimp only at hreqK
      have htr : commitTrailer cand = some (.land c v) := by rw [← hreqK]; exact mkCand_trailer _ _ _
      have hl_in : { commit := cand, change := c, ver := v } ∈ (applyCommitToDb sCr cand).landings := by
        simp [applyCommitToDb, htr]
      obtain ⟨suf, hsuf⟩ := hm_after.landings_pfx
      have hl_s' : { commit := cand, change := c, ver := v } ∈ s'.landings := by
        rw [hsuf]; exact List.mem_append_left _ hl_in
      have hcand_not_db2 : cand ∉ s2.dbChain := h3.mkCand_not_in_db e.id e.kind
      have hnr_db : cand ∉ (applyCommitToDb sCr cand).reverted := by
        simp only [applyCommitToDb, htr]
        intro hr; exact hcand_not_db2 (h3.reverted_on_dbChain cand hr)
      have hguard : ∀ x ∈ (applyCommitToDb sCr cand).wanted,
          (∀ l, x.kind = .revert l → l ≠ cand) ∧
          (∀ to up, x.kind = .rollback to up → commitDepth up < commitDepth cand) := by
        intro x hx
        have hpop_sub : x ∈ sCr.wanted := by
          simp only [applyCommitToDb, htr] at hx
          cases hpop : popEntryByKind (.land c v) sCr.wanted with
          | mk o w' =>
            rw [hpop] at hx; dsimp only at hx
            cases o with
            | none =>
              have := (popEntryByKind_none (by rw [hpop])).1
              rw [hpop] at this; dsimp only at this; rw [this] at hx; exact hx
            | some e0 =>
              obtain ⟨_, p0, s0, hw0, hr0, _⟩ := popEntryByKind_some hpop
              rw [hw0]; rw [hr0] at hx; simp only [List.mem_append, List.mem_cons] at hx ⊢
              rcases hx with hx | hx <;> simp [hx]
        obtain ⟨h1, h2'⟩ := hcr_inv.active_targets_on_db x hpop_sub
        refine ⟨fun l hl => fun hEq => hcand_not_db2 (hEq ▸ h1 l hl), fun to up hrb => ?_⟩
        have hle := strictDepth_le_head h3.dbChain_nonempty h3.db_strict_depth up (h2' to up hrb).2
        have hdep : commitDepth cand = commitDepth (chainHead s2.dbChain) + 1 := mkCand_depth _ _ _
        omega
      have hnr_s' : cand ∉ s'.reverted := by
        rw [hs'eq]
        exact passFuel_no_revert_new mf cand _ _ hdb_inv hdb_ref (Nat.lt_succ_self _) hnr_db hguard
      have hlive : isLiveLanded s' c v = true :=
        List.any_eq_true.2 ⟨{ commit := cand, change := c, ver := v },
          liveLandings_mem.2 ⟨hl_s', hnr_s'⟩, by simp⟩
      unfold mutateEnqueue; dsimp only
      split
      · rfl
      · split
        · rfl
        · rfl
    | revert l =>
      dsimp only at hreqK
      have htr : commitTrailer cand = some (.revert l) := by rw [← hreqK]; exact mkCand_trailer _ _ _
      have hrev_db : l ∈ (applyCommitToDb sCr cand).reverted := by
        simp only [applyCommitToDb, htr]
        exact appendUnique_mem.2 (Or.inr rfl)
      have hrev_s' : l ∈ s'.reverted := hm_after.reverted_sub l hrev_db
      have hcont : s'.reverted.contains l = true := List.contains_iff_mem.2 hrev_s'
      unfold mutateEnqueue; dsimp only
      simp only [hcont, Bool.or_true, ↓reduceIte]
    | rollback to exp =>
      obtain ⟨hreqK, hdbEq⟩ := hreqK
      have htr : commitTrailer cand = some (.rollback to exp) := by rw [← hreqK]; exact mkCand_trailer _ _ _
      have hdb_cand : cand ∈ (applyCommitToDb sCr cand).dbChain := by
        simp [applyCommitToDb, htr]
      have hcand_s' : cand ∈ s'.dbChain := hm_after.db_sub cand hdb_cand
      have hle := strictDepth_le_head h'.dbChain_nonempty h'.db_strict_depth cand hcand_s'
      have hdep : commitDepth cand = commitDepth exp + 1 := by
        have : dbMain s2 = exp := by rw [← hdbEq]; simp [dbMain, hs2_db]
        rw [mkCand_depth, this]
      have hne : dbMain s' ≠ exp := by
        intro hEq; unfold dbMain at hEq; rw [hEq] at hle; omega
      unfold mutateEnqueue; dsimp only
      have hbne : (dbMain s' != exp) = true := bne_iff_ne.2 hne
      simp [hbne]
  -- Now split by `req`!
  cases req with
  | land c v =>
    have hmut_def : s2 = mutateEnqueue (.land c v) at_ s1 := rfl
    unfold mutateEnqueue at hmut_def; dsimp only at hmut_def
    split at hmut_def
    · exact hnoop_case hmut_def
    · split at hmut_def
      · exact hnoop_case hmut_def
      · split at hmut_def
        · exact hnoop_case hmut_def
        · split at hmut_def
          · exact hnoop_case hmut_def
          · cases hrep : replaceInPlace c v s1.verdicts s1.wanted with
            | mk b pair =>
              rcases pair with ⟨wanted', v'⟩
              rw [hrep] at hmut_def
              cases b
              · simp only [Bool.false_eq_true, ite_false] at hmut_def
                split at hmut_def
                · exact hnoop_case hmut_def
                · -- Appended fresh entry `e` at end of `s1.wanted`
                  let e : Entry := { id := s1.nextId, kind := .land c v, enqueuedAt := at_, cand := none }
                  have hs2_eq : s2 = { s1 with wanted := s1.wanted ++ [e], nextId := s1.nextId + 1 } := hmut_def
                  obtain ⟨hqPfx, hfresh⟩ := happend_fresh (.land c v)
                  have hdirty := pass_single_dirty_entry mf h3 href3
                    (pfx := s1.wanted) (sfx := []) (e := e) (by simp [hs2_eq]) rfl
                    (by rw [hs2_eq]; exact hqPfx) (by simp) (by rw [hs2_eq]; exact hfresh)
                  rcases hdirty with ⟨e1, he1, hk1⟩ | ⟨_, hw', hme⟩ | hland
                  · unfold mutateEnqueue; dsimp only
                    split
                    · rfl
                    · have hany : s'.wanted.any (fun x => x.kind == .land c v) = true :=
                        List.any_eq_true.2 ⟨e1, he1, by simp [hk1, e]⟩
                      simp [hany]
                  · unfold mutateEnqueue; dsimp only
                    have hf : (replaceInPlace c v s1.verdicts s1.wanted).1 = false := by rw [hrep]
                    obtain ⟨_, _, hall⟩ := replaceInPlace_false hf
                    have hrep' : (replaceInPlace c v s'.verdicts s'.wanted).1 = false := by
                      cases hb' : (replaceInPlace c v s'.verdicts s'.wanted).1
                      · rfl
                      · exfalso
                        cases hrr : replaceInPlace c v s'.verdicts s'.wanted with
                        | mk bb pp =>
                          rcases pp with ⟨ww, vv⟩
                          rw [hrr] at hb'; dsimp only at hb'; subst hb'
                          obtain ⟨p0, s0, e0, v0, hw0, hek0, _, _, _⟩ := replaceInPlace_true hrr
                          have he0 : e0 ∈ s1.wanted := by
                            have : e0 ∈ s'.wanted := by rw [hw0]; simp
                            rw [hw', List.append_nil] at this; exact this
                          exact hall e0 he0 v0 hek0
                    split
                    · rfl
                    · split
                      · rfl
                      · split
                        · rfl
                        · split
                          · rfl
                          · cases hrr : replaceInPlace c v s'.verdicts s'.wanted with
                            | mk bb pp =>
                              rcases pp with ⟨ww, vv⟩
                              rw [hrr] at hrep'; dsimp only at hrep'; subst hrep'
                              simp only [Bool.false_eq_true, ↓reduceIte]
                  · exact hlanded_noop (by rw [hs2_eq]) (by simp [hs2_eq]) rfl rfl hland
              · -- In-place replaced `e` (`v0 -> v`) inside `s1.wanted`
                simp only [ite_true] at hmut_def
                obtain ⟨pfx, sfx, e0, v0, hw1, hek0, hw', hv', _⟩ := replaceInPlace_true hrep
                let e : Entry := { e0 with kind := .land c v, cand := none }
                have hs2_eq : s2 =
                  { s1 with
                    wanted   := pfx ++ e :: sfx
                    verdicts := delOptCandVerdicts s1.verdicts (e0.cand.map (·.commit)) } := by
                  rw [hmut_def, hw', hv']
                have he0_mem : e0 ∈ s1.wanted := by rw [hw1]; simp
                have hnd1 := h2.wanted_ids_nodup
                rw [hw1, List.map_append, List.map_cons] at hnd1
                have hnd1' := List.nodup_append.1 hnd1
                have hq_other : ∀ x, (x ∈ pfx ∨ x ∈ sfx) → QuiescentEntry s2 x := by
                  intro x hx
                  have hx1 : x ∈ s1.wanted := by
                    rw [hw1]; simp only [List.mem_append, List.mem_cons]; rcases hx with hx | hx <;> simp [hx]
                  obtain ⟨⟨cx, hcx⟩, hff, hap⟩ := hq2.2 x hx1
                  have hx_ne : x.id ≠ e0.id := by
                    intro hEq
                    rcases hx with hx | hx
                    · exact hnd1'.2.2 x.id (List.mem_map.2 ⟨x, hx, rfl⟩) e0.id (by simp) hEq
                    · exact (List.nodup_cons.1 hnd1'.2.1).1 (List.mem_map.2 ⟨x, hx, hEq⟩)
                  have hne_cand : e0.cand.map (·.commit) ≠ some cx := by
                    intro hEq
                    cases hec0 : e0.cand with
                    | none => rw [hec0] at hEq; simp at hEq
                    | some ec0 =>
                      rw [hec0] at hEq; simp only [Option.map_some, Option.some.injEq] at hEq
                      exact hx_ne (by rw [h2.active_cand_unique he0_mem hx1 hec0 hcx hEq])
                  have hagree : ∀ b y, (x.cand.map (·.commit) = some y ∨ entryVersion x.kind = some y) →
                      s2.verdicts b y = s1.verdicts b y := by
                    intro b y hy
                    rw [hs2_eq]; dsimp only
                    apply delOptCandVerdicts_ne
                    rcases hy with hy | hy
                    · rw [hcx] at hy; simp only [Option.map_some, Option.some.injEq] at hy
                      rw [← hy]; exact hne_cand
                    · cases hec0 : e0.cand with
                      | none => simp
                      | some ec0 =>
                        obtain ⟨hmk0, _⟩ := h2.active_cand_wf e0 he0_mem ec0 hec0
                        intro hEq; simp only [Option.map_some, Option.some.injEq] at hEq
                        have hisC := mkCand_isCand ec0.base e0.id e0.kind
                        rw [← hmk0, hEq] at hisC
                        cases hkx : x.kind <;> rw [hkx] at hy <;> simp [entryVersion] at hy
                        subst hy; simp [Commit.isCand] at hisC
                  obtain ⟨hff', hap', _⟩ := unrelated_verdicts_irrelevant s1.required s2.verdicts s1.verdicts x hagree
                  refine ⟨⟨cx, by rw [hs2_eq]; exact hcx⟩, ?_, ?_⟩
                  · have hreq : s2.required = s1.required := by rw [hs2_eq]
                    rw [hreq, hff', hff]
                  · have hreq : s2.required = s1.required := by rw [hs2_eq]
                    rw [hreq, hap', hap]
                have hfresh : ∀ by_, s2.verdicts by_ (mkCand (dbMain s2) e.id e.kind) = none := by
                  intro by_
                  apply h3.fresh_cand_no_verdict (id := e.id) (k := e.kind)
                  cases ha : isActiveCand s2 (mkCand (dbMain s2) e.id e.kind)
                  · rfl
                  · exfalso
                    obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 ha
                    cases hycand : y.cand with
                    | none => rw [hycand] at hyc; simp at hyc
                    | some yc =>
                      rw [hycand] at hyc; simp only [Option.map_some, beq_iff_eq, Option.some.injEq] at hyc
                      obtain ⟨hmk, _⟩ := h3.active_cand_wf y hy yc hycand
                      rw [hmk] at hyc
                      obtain ⟨_, hid, _⟩ := mkCand_inj hyc
                      rw [hs2_eq] at hy; simp only [List.mem_append, List.mem_cons] at hy
                      rcases hy with hy | rfl | hy
                      · exact hnd1'.2.2 y.id (List.mem_map.2 ⟨y, hy, rfl⟩) e0.id (by simp) hid
                      · simp [e] at hycand
                      · exact (List.nodup_cons.1 hnd1'.2.1).1 (List.mem_map.2 ⟨y, hy, hid⟩)
                have hdirty := pass_single_dirty_entry mf h3 href3
                  (pfx := pfx) (sfx := sfx) (e := e) (by rw [hs2_eq]) rfl
                  (fun x hx => hq_other x (Or.inl hx)) (fun x hx => hq_other x (Or.inr hx)) hfresh
                rcases hdirty with ⟨e1, he1, hk1⟩ | ⟨_, hw'', hme⟩ | hland
                · unfold mutateEnqueue; dsimp only
                  split
                  · rfl
                  · have hany : s'.wanted.any (fun x => x.kind == .land c v) = true :=
                      List.any_eq_true.2 ⟨e1, he1, by simp [hk1, e]⟩
                    simp [hany]
                · unfold mutateEnqueue; dsimp only
                  have hrep' : (replaceInPlace c v s'.verdicts s'.wanted).1 = false := by
                    cases hb' : (replaceInPlace c v s'.verdicts s'.wanted).1
                    · rfl
                    · exfalso
                      cases hrr : replaceInPlace c v s'.verdicts s'.wanted with
                      | mk bb pp =>
                        rcases pp with ⟨ww, vv⟩
                        rw [hrr] at hb'; dsimp only at hb'; subst hb'
                        obtain ⟨p0, s0, x, vx, hw0, hxk, _, _, _⟩ := replaceInPlace_true hrr
                        have hx_mem : x ∈ pfx ++ sfx := by
                          rw [← hw'', hw0]; simp
                        have hx1 : x ∈ s1.wanted := by
                          rw [hw1]; simp only [List.mem_append, List.mem_cons] at hx_mem ⊢
                          rcases hx_mem with hx_mem | hx_mem <;> simp [hx_mem]
                        have hid := h2.one_land_per_change x hx1 e0 he0_mem c vx v0 hxk hek0
                        simp only [List.mem_append] at hx_mem
                        rcases hx_mem with hx_mem | hx_mem
                        · exact hnd1'.2.2 x.id (List.mem_map.2 ⟨x, hx_mem, rfl⟩) e0.id (by simp) hid
                        · exact (List.nodup_cons.1 hnd1'.2.1).1 (List.mem_map.2 ⟨x, hx_mem, hid⟩)
                  split
                  · rfl
                  · split
                    · rfl
                    · split
                      · rfl
                      · split
                        · rfl
                        · cases hrr : replaceInPlace c v s'.verdicts s'.wanted with
                          | mk bb pp =>
                            rcases pp with ⟨ww, vv⟩
                            rw [hrr] at hrep'; dsimp only at hrep'; subst hrep'
                            simp only [Bool.false_eq_true, ↓reduceIte]
                · exact hlanded_noop (by rw [hs2_eq]) (by rw [hs2_eq]) rfl rfl hland
  | revert l =>
    have hmut_def : s2 = mutateEnqueue (.revert l) at_ s1 := rfl
    unfold mutateEnqueue at hmut_def; dsimp only at hmut_def
    split at hmut_def
    · exact hnoop_case hmut_def
    · split at hmut_def
      · exact hnoop_case hmut_def
      · split at hmut_def
        · exact hnoop_case hmut_def
        · let e : Entry := { id := s1.nextId, kind := .revert l, enqueuedAt := at_, cand := none }
          have hs2_eq : s2 = { s1 with wanted := s1.wanted ++ [e], nextId := s1.nextId + 1 } := hmut_def
          obtain ⟨hqPfx, hfresh⟩ := happend_fresh (.revert l)
          have hdirty := pass_single_dirty_entry mf h3 href3
            (pfx := s1.wanted) (sfx := []) (e := e) (by simp [hs2_eq]) rfl
            (by rw [hs2_eq]; exact hqPfx) (by simp) (by rw [hs2_eq]; exact hfresh)
          rcases hdirty with ⟨e1, he1, hk1⟩ | ⟨_, _, hme⟩ | hland
          · unfold mutateEnqueue; dsimp only
            split
            · rfl
            · have hany : s'.wanted.any (fun x => x.kind == .revert l) = true :=
                List.any_eq_true.2 ⟨e1, he1, by simp [hk1, e]⟩
              simp [hany]
          · unfold mutateEnqueue; dsimp only
            split
            · rfl
            · split
              · rfl
              · rfl
          · exact hlanded_noop (by rw [hs2_eq]) (by simp [hs2_eq]) rfl rfl hland
  | rollback to exp =>
    have hmut_def : s2 = mutateEnqueue (.rollback to exp) at_ s1 := rfl
    unfold mutateEnqueue at hmut_def; dsimp only at hmut_def
    split at hmut_def
    · exact hnoop_case hmut_def
    · rename_i hdbNe
      have hdbEq : dbMain s1 = exp := by
        cases hEq : (dbMain s1 == exp)
        · simp [bne, hEq] at hdbNe
        · exact beq_iff_eq.1 hEq
      split at hmut_def
      · exact hnoop_case hmut_def
      · split at hmut_def
        · exact hnoop_case hmut_def
        · split at hmut_def
          · exact hnoop_case hmut_def
          · let e : Entry := { id := s1.nextId, kind := .rollback to exp, enqueuedAt := at_, cand := none }
            have hs2_eq : s2 = { s1 with wanted := s1.wanted ++ [e], nextId := s1.nextId + 1 } := hmut_def
            obtain ⟨hqPfx, hfresh⟩ := happend_fresh (.rollback to exp)
            have hdirty := pass_single_dirty_entry mf h3 href3
              (pfx := s1.wanted) (sfx := []) (e := e) (by simp [hs2_eq]) rfl
              (by rw [hs2_eq]; exact hqPfx) (by simp) (by rw [hs2_eq]; exact hfresh)
            rcases hdirty with ⟨e1, he1, hk1⟩ | ⟨_, _, hme⟩ | hland
            · unfold mutateEnqueue; dsimp only
              split
              · rfl
              · split
                · rfl
                · have hany : s'.wanted.any (fun x => x.kind == .rollback to exp) = true :=
                    List.any_eq_true.2 ⟨e1, he1, by simp [hk1, e]⟩
                  simp [hany]
            · unfold mutateEnqueue; dsimp only
              split
              · rfl
              · split
                · rfl
                · split
                  · rfl
                  · rfl
            · exact hlanded_noop (by rw [hs2_eq]) (by simp [hs2_eq]) rfl ⟨rfl, hdbEq⟩ hland

theorem enqueue_crash_retry (mf : MergeFn) {s : State} (h : Inv s)
    (req : EnqReq) (at_ : Nat) (cp : CrashPoint) :
    step mf (stepCrash mf s (.enqueue req at_) cp) (.enqueue req at_) =
    step mf s (.enqueue req at_) := by
  cases cp with
  | passAt idx =>
    obtain ⟨h1, href1⟩ := reconcile_inv mf h
    obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
    obtain ⟨h3, href3⟩ := mutateEnqueue_inv req at_ h2 hq2.1
    let s2 := mutateEnqueue req at_ (pass mf (reconcile mf s))
    have hrec : reconcile mf (passCrash mf idx s2) = pass mf s2 :=
      reconcile_passCrash mf idx h3 href3
    have hid := enqueue_idemp mf h req at_
    have hq' := (pass_inv mf h3 href3).2
    have hrec' : reconcile mf (pass mf s2) = pass mf s2 := reconcile_eq_of_eq mf hq'.1
    change pass mf (mutateEnqueue req at_ (pass mf (reconcile mf (passCrash mf idx s2)))) = pass mf s2
    change pass mf (mutateEnqueue req at_ (pass mf (reconcile mf (pass mf s2)))) = pass mf s2 at hid
    rw [hrec]
    rw [hrec'] at hid
    exact hid
  | passBeforeAt idx =>
    obtain ⟨h1, href1⟩ := reconcile_inv mf h
    obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
    dsimp only [stepCrash, step]
    rw [reconcile_passCrash mf idx h1 href1, pass_of_quiescent mf hq2]
  | advanceRef =>
    dsimp only [stepCrash]
    exact enqueue_idemp mf h req at_

/-! ## Unified Property 5 theorems covering every write and every crash point -/

/-- Property 5a: executing any action twice produces the exact same state as executing it once. -/
theorem step_idemp (mf : MergeFn) {s : State} (h : Inv s) (act : Act) :
    step mf (step mf s act) act = step mf s act := by
  cases act with
  | enqueue req at_ => exact enqueue_idemp mf h req at_
  | cancel id exp   => exact cancel_idemp mf h id exp
  | cancelChange ch => exact cancelChange_idemp mf h ch
  | verdict by_ c d => exact verdict_idemp mf h by_ c d
  | advance eid exp => exact advance_idemp mf h eid exp
  | setChecks req   => rfl
  | reconcile       => exact reconcile_idemp mf h

/-- Property 5b: crashing between `refMain` update and SQLite commit during any action, then
retrying that same action, produces the exact same state as executing it without crashing. -/
theorem stepCrash_retry (mf : MergeFn) {s : State} (h : Inv s) (act : Act) (cp : CrashPoint) :
    step mf (stepCrash mf s act cp) act = step mf s act := by
  cases act with
  | enqueue req at_ => exact enqueue_crash_retry mf h req at_ cp
  | verdict by_ c d => exact verdict_crash_retry mf h by_ c d cp
  | advance eid exp => exact advance_crash_retry mf h eid exp cp
  | cancel id exp   => cases cp <;> exact cancel_idemp mf h id exp
  | cancelChange ch => cases cp <;> exact cancelChange_idemp mf h ch
  | setChecks req   => cases cp <;> rfl
  | reconcile       => cases cp <;> exact reconcile_idemp mf h

end QueueV3
