import AigitFormal.QueueV3.Safety

/-!
# QueueV3 `verdict` idempotency and crash-retry (Property 5)

Proves `verdict_idemp` and `verdict_crash_retry`: writing the same verdict twice, or crashing
during the resulting `pass` and retrying the verdict, leaves the exact same state as doing it
once without crashing.
-/

namespace QueueV3

theorem setVerdict_of_eq {v : Verdicts} {by_ : CheckName} {c : Commit} {dec : Option Decision}
    (h : v by_ c = dec) : setVerdict v by_ c dec = v := by
  funext b x
  unfold setVerdict
  by_cases hbx : b = by_ ∧ x = c
  · obtain ⟨rfl, rfl⟩ := hbx; simp [h]
  · have hf : (b == by_ && x == c) = false := by
      cases hb : (b == by_) <;> cases hx : (x == c) <;> simp
      exact hbx ⟨beq_iff_eq.1 hb, beq_iff_eq.1 hx⟩
    simp [hf]

/-- Depth bound ensuring no freshly rebuilt candidate during `pass` can collide with `c`. -/
private def CandBound (c : Commit) (s : State) (rem : List Entry) : Prop :=
  c.isCand = true → c ∉ s.dbChain →
    commitDepth c ≤ commitDepth (dbMain s) ∨
    (commitDepth c = commitDepth (dbMain s) + 1 ∧
      ∀ e ∈ rem, ∃ ec, e.cand = some ec ∧ ec.base = dbMain s)

private theorem isVerdictTarget_not_removed_cand {s : State} {e : Entry} {keptRev rest : List Entry}
    (hinv : Inv { s with wanted := keptRev.reverse ++ e :: rest }) {ec : Candidate}
    (hec : e.cand = some ec) {c : Commit}
    (ht' : isVerdictTarget { s with wanted := keptRev.reverse ++ rest } c = true) :
    c ≠ ec.commit ∧ isVerdictTarget { s with wanted := keptRev.reverse ++ e :: rest } c = true := by
  let sOld := { s with wanted := keptRev.reverse ++ e :: rest }
  have he_mem : e ∈ sOld.wanted := by simp [sOld]
  have htOld : isVerdictTarget sOld c = true := by
    unfold isVerdictTarget at ht' ⊢
    cases hc : c with
    | ver _ _ => rfl
    | init | ext _ _ | bogus _ | candLand _ _ _ _ | candRevert _ _ _ | candRollback _ _ _ _ =>
      rw [hc] at ht'
      simp only [Bool.or_eq_true, List.contains_iff_mem] at ht' ⊢
      rcases ht' with hdb | hact
      · exact Or.inl hdb
      · right
        obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 hact
        have hyOld : y ∈ sOld.wanted := by
          simp only [sOld, List.mem_append, List.mem_cons] at hy ⊢
          rcases hy with hy | hy <;> simp [hy]
        exact List.any_eq_true.2 ⟨y, hyOld, hyc⟩
  refine ⟨?_, htOld⟩
  intro hEq; subst hEq
  have hnotdb := hinv.active_cand_not_in_db he_mem hec
  obtain ⟨hmk, _⟩ := hinv.active_cand_wf e he_mem ec hec
  have hisC : ec.commit.isCand = true := by rw [hmk, mkCand_isCand]
  unfold isVerdictTarget at ht'
  cases hcc : ec.commit <;> rw [hcc] at hisC <;> simp [Commit.isCand] at hisC
  all_goals
    rw [hcc] at ht' hnotdb
    simp only [Bool.or_eq_true, List.contains_iff_mem] at ht'
    rcases ht' with hdb | hact
    · exact hnotdb hdb
    · obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 hact
      have hyOld : y ∈ sOld.wanted := by
        simp only [sOld, List.mem_append, List.mem_cons] at hy ⊢
        rcases hy with hy | hy <;> simp [hy]
      cases hycand : y.cand with
      | none => rw [hycand] at hyc; simp at hyc
      | some yc =>
        rw [hycand] at hyc; simp only [Option.map_some, beq_iff_eq, Option.some.injEq] at hyc
        have hyeq := hinv.active_cand_unique he_mem hyOld hec hycand (by rw [hcc, hyc])
        subst hyeq
        have hnd := hinv.wanted_ids_nodup
        simp only [List.map_append, List.map_cons] at hnd
        have hnd' := List.nodup_append.1 hnd
        simp only [List.mem_append] at hy
        rcases hy with hy | hy
        · exact hnd'.2.2 e.id (List.mem_map.2 ⟨e, hy, rfl⟩) e.id (by simp) rfl
        · exact (List.nodup_cons.1 hnd'.2.1).1 (List.mem_map.2 ⟨e, hy, rfl⟩)

private theorem isVerdictTarget_of_sub {s : State} {e : Entry} {keptRev rest : List Entry} {c : Commit}
    (ht' : isVerdictTarget { s with wanted := keptRev.reverse ++ rest } c = true) :
    isVerdictTarget { s with wanted := keptRev.reverse ++ e :: rest } c = true := by
  unfold isVerdictTarget at ht' ⊢
  cases hc : c with
  | ver _ _ => rfl
  | init | ext _ _ | bogus _ | candLand _ _ _ _ | candRevert _ _ _ | candRollback _ _ _ _ =>
    rw [hc] at ht'
    simp only [Bool.or_eq_true, List.contains_iff_mem] at ht' ⊢
    rcases ht' with hdb | hact
    · exact Or.inl hdb
    · right
      obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 hact
      refine List.any_eq_true.2 ⟨y, ?_, hyc⟩
      simp only [List.mem_append, List.mem_cons] at hy ⊢
      rcases hy with hy | hy <;> simp [hy]

private theorem isVerdictTarget_after_rebuild {s : State} {e : Entry} {keptRev rest : List Entry}
    {c : Commit}
    (hneNew : c ≠ mkCand (dbMain s) e.id e.kind)
    (ht' : isVerdictTarget { s with wanted := keptRev.reverse ++
      { e with cand := some { commit := mkCand (dbMain s) e.id e.kind, base := dbMain s } } :: rest } c = true) :
    isVerdictTarget { s with wanted := keptRev.reverse ++ rest } c = true := by
  unfold isVerdictTarget at ht' ⊢
  cases hc : c with
  | ver _ _ => rfl
  | init | ext _ _ | bogus _ | candLand _ _ _ _ | candRevert _ _ _ | candRollback _ _ _ _ =>
    rw [hc] at ht'
    simp only [Bool.or_eq_true, List.contains_iff_mem] at ht' ⊢
    rcases ht' with hdb | hact
    · exact Or.inl hdb
    · right
      obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 hact
      simp only [List.mem_append, List.mem_cons] at hy
      rcases hy with hy | rfl | hy
      · exact List.any_eq_true.2 ⟨y, List.mem_append_left _ hy, hyc⟩
      · simp only [Option.map_some, beq_iff_eq, Option.some.injEq] at hyc
        exact absurd (hc.trans hyc.symm) hneNew
      · exact List.any_eq_true.2 ⟨y, List.mem_append_right _ hy, hyc⟩

/-- `passScan` preserves `isVerdictTarget s c = true → s.verdicts by_ c = dec` and `CandBound`. -/
private theorem passScan_preserves_verdict (mf : MergeFn) (by_ : CheckName) (c : Commit) (dec : Option Decision) :
    ∀ (rem keptRev : List Entry) (s : State),
      ScanInv s keptRev rem →
      CandBound c s rem →
      (isVerdictTarget { s with wanted := keptRev.reverse ++ rem } c = true → s.verdicts by_ c = dec) →
      match passScan mf s keptRev rem with
      | .done s' =>
        isVerdictTarget s' c = true → s'.verdicts by_ c = dec
      | .landed sCr _ =>
        (isVerdictTarget sCr c = true → sCr.verdicts by_ c = dec) ∧
        (c.isCand = true → c ∉ sCr.dbChain → commitDepth c ≤ commitDepth (dbMain sCr) + 1)
  | [], keptRev, s, _, _, hv => by
    simp only [passScan]
    simpa [List.append_nil] using hv
  | e :: rest, keptRev, s, h, hcb, hv => by
    have hs1 := scanInv_ensureCand (mf := mf) h
    have hinv0 := h.1
    have hcb_rest : CandBound c s rest := fun hisC hnotdb => by
      rcases hcb hisC hnotdb with hle | ⟨heq, hall⟩
      · exact Or.inl hle
      · exact Or.inr ⟨heq, fun x hx => hall x (List.mem_cons_of_mem _ hx)⟩
    have hne_fresh : (e.cand = none ∨ ∃ ec, e.cand = some ec ∧ ec.base ≠ dbMain s) →
        c ≠ mkCand (dbMain s) e.id e.kind := by
      intro hstale hEq
      have hisC : c.isCand = true := by rw [hEq, mkCand_isCand]
      have hnotdb : c ∉ s.dbChain := by rw [hEq]; exact hinv0.mkCand_not_in_db e.id e.kind
      rcases hcb hisC hnotdb with hle | ⟨_, hall⟩
      · rw [hEq, mkCand_depth] at hle; omega
      · obtain ⟨ec, hec, hbase⟩ := hall e (List.mem_cons_self ..)
        rcases hstale with hnone | ⟨ec', hec', hne⟩
        · rw [hec] at hnone; cases hnone
        · rw [hec] at hec'; injection hec' with heq; subst heq; exact hne hbase
    dsimp only [passScan]
    cases he1 : ensureCand mf s e with
    | ended ended v1 =>
      rw [he1] at hs1; dsimp only
      let sNext : State :=
        { s with
          verdicts := v1
          outcomes := s.outcomes ++ [ended]
          wanted   := keptRev.reverse ++ rest }
      have hv1 : isVerdictTarget sNext c = true → v1 by_ c = dec := by
        intro ht'
        have ht0 : isVerdictTarget { s with wanted := keptRev.reverse ++ rest } c = true := ht'
        unfold ensureCand at he1
        cases hec : e.cand with
        | none =>
          rw [hec] at he1; unfold buildNewCand at he1; dsimp only at he1
          have hveq : v1 = s.verdicts := by
            split at he1
            · injection he1 with _ h; exact h.symm
            · cases hm : mf (dbMain s) e.kind <;> rw [hm] at he1 <;> simp at he1
              all_goals exact he1.2.symm
          rw [hveq]; exact hv (isVerdictTarget_of_sub ht0)
        | some ec =>
          rw [hec] at he1; dsimp only at he1
          cases hbase : (ec.base == dbMain s)
          · rw [hbase] at he1; simp only [Bool.false_eq_true, ite_false] at he1
            unfold buildNewCand at he1; dsimp only at he1
            have hveq : v1 = delCommitVerdicts s.verdicts ec.commit := by
              split at he1
              · injection he1 with _ h; exact h.symm
              · cases hm : mf (dbMain s) e.kind <;> rw [hm] at he1 <;> simp at he1
                all_goals exact he1.2.symm
            obtain ⟨hne, htOld⟩ := isVerdictTarget_not_removed_cand hinv0 hec ht0
            rw [hveq, delCommitVerdicts_ne _ _ _ _ hne]
            exact hv htOld
          · rw [hbase] at he1; simp at he1
      exact passScan_preserves_verdict mf by_ c dec rest keptRev _ hs1 hcb_rest hv1
    | ready e1 v1 =>
      rw [he1] at hs1; dsimp only
      obtain ⟨_, _, _, ⟨cand1, hcand1⟩, hsc1⟩ := hs1
      let sMid : State := { s with verdicts := v1, wanted := keptRev.reverse ++ e1 :: rest }
      have hv1 : isVerdictTarget sMid c = true → v1 by_ c = dec := by
        intro ht'
        have ht0 : isVerdictTarget { s with wanted := keptRev.reverse ++ e1 :: rest } c = true := ht'
        unfold ensureCand at he1
        cases hec : e.cand with
        | none =>
          rw [hec] at he1; unfold buildNewCand at he1; dsimp only at he1
          have hre : e1 = { e with cand := some { commit := mkCand (dbMain s) e.id e.kind, base := dbMain s } } ∧
              v1 = s.verdicts := by
            split at he1
            · cases he1
            · cases hm : mf (dbMain s) e.kind <;> rw [hm] at he1 <;> simp at he1
              exact ⟨he1.1.symm, he1.2.symm⟩
          rw [hre.2]; rw [hre.1] at ht0
          have htRest := isVerdictTarget_after_rebuild (hne_fresh (Or.inl hec)) ht0
          exact hv (isVerdictTarget_of_sub htRest)
        | some ec =>
          rw [hec] at he1; dsimp only at he1
          cases hbase : (ec.base == dbMain s)
          · rw [hbase] at he1; simp only [Bool.false_eq_true, ite_false] at he1
            unfold buildNewCand at he1; dsimp only at he1
            have hre : e1 = { e with cand := some { commit := mkCand (dbMain s) e.id e.kind, base := dbMain s } } ∧
                v1 = delCommitVerdicts s.verdicts ec.commit := by
              split at he1
              · cases he1
              · cases hm : mf (dbMain s) e.kind <;> rw [hm] at he1 <;> simp at he1
                exact ⟨he1.1.symm, he1.2.symm⟩
            have hneBase : ec.base ≠ dbMain s := fun hEq => by simp [hEq] at hbase
            rw [hre.1] at ht0
            have htRest := isVerdictTarget_after_rebuild (hne_fresh (Or.inr ⟨ec, hec, hneBase⟩)) ht0
            obtain ⟨hne, htOld⟩ := isVerdictTarget_not_removed_cand hinv0 hec htRest
            rw [hre.2, delCommitVerdicts_ne _ _ _ _ hne]
            exact hv htOld
          · rw [hbase] at he1; simp only [ite_true, Step1Res.ready.injEq] at he1
            obtain ⟨rfl, rfl⟩ := he1
            exact hv ht0
      cases hff : firstFail s.required v1 e1 with
      | some byF =>
        dsimp only
        let endedHook : EndedEntry := {
          id := e1.id, kind := e1.kind, enqueuedAt := e1.enqueuedAt,
          mainAt := dbMain s, cand := e1.cand, outcome := .rejected (.hook byF)
        }
        have hv_sub : ∀ b x, delOptCandVerdicts v1 (e1.cand.map (·.commit)) b x ≠ none →
            v1 b x ≠ none ∧ e1.cand.map (·.commit) ≠ some x := by
          intro b x hv'
          by_cases hx : e1.cand.map (·.commit) = some x
          · rw [hx] at hv'; simp [delOptCandVerdicts, delCommitVerdicts] at hv'
          · rw [delOptCandVerdicts_ne _ _ _ _ hx] at hv'; exact ⟨hv', hx⟩
        have hv_other : ∀ b x, e1.cand.map (·.commit) ≠ some x →
            delOptCandVerdicts v1 (e1.cand.map (·.commit)) b x = v1 b x :=
          fun b x hx => delOptCandVerdicts_ne _ _ _ _ hx
        have hsc2 := scanInv_end_entry hsc1 endedHook rfl (by simp [endedHook]) (by simp [endedHook]) hv_sub hv_other
        let sHook : State :=
          { s with
            verdicts := delOptCandVerdicts v1 (e1.cand.map (·.commit))
            outcomes := s.outcomes ++ [endedHook]
            wanted   := keptRev.reverse ++ rest }
        have hv2 : isVerdictTarget sHook c = true →
            delOptCandVerdicts v1 (e1.cand.map (·.commit)) by_ c = dec := by
          intro ht'
          obtain ⟨hne, htOld⟩ := isVerdictTarget_not_removed_cand hsc1.1 hcand1 ht'
          rw [hcand1]; simp only [Option.map_some, delOptCandVerdicts]
          rw [delCommitVerdicts_ne _ _ _ _ hne]
          exact hv1 htOld
        exact passScan_preserves_verdict mf by_ c dec rest keptRev _ hsc2 hcb_rest hv2
      | none =>
        dsimp only
        cases hap : allPass s.required v1 e1
        · simp only [Bool.false_eq_true, ite_false]
          obtain ⟨hinv1, href1, hkept1⟩ := hsc1
          have hw_eq : (e1 :: keptRev).reverse ++ rest = keptRev.reverse ++ e1 :: rest := by
            simp [List.reverse_cons, List.append_assoc]
          have hsc_next : ScanInv { s with verdicts := v1 } (e1 :: keptRev) rest := by
            refine ⟨by dsimp only [ScanInv]; rw [hw_eq]; exact hinv1, href1, ?_⟩
            intro y hy
            simp only [List.mem_cons] at hy
            rcases hy with rfl | hy
            · exact ⟨⟨cand1, hcand1⟩, hff, hap⟩
            · simpa [hw_eq] using hkept1 y hy
          exact passScan_preserves_verdict mf by_ c dec rest (e1 :: keptRev) _ hsc_next hcb_rest
            (by simpa [hw_eq] using hv1)
        · simp only [↓reduceIte, hcand1]
          refine ⟨hv1, ?_⟩
          intro hisC hnotdb
          rcases hcb hisC hnotdb with hle | ⟨heq, _⟩
          · exact Nat.le_succ_of_le hle
          · exact Nat.le_of_eq heq

private theorem passFuel_preserves_verdict (mf : MergeFn) (by_ : CheckName) (c : Commit) (dec : Option Decision) :
    ∀ (fuel : Nat) (s : State),
      Inv s → s.refChain = s.dbChain → s.wanted.length < fuel →
      CandBound c s s.wanted →
      (isVerdictTarget s c = true → s.verdicts by_ c = dec) →
      isVerdictTarget (passFuel mf fuel s) c = true →
      (passFuel mf fuel s).verdicts by_ c = dec
  | 0, _, _, _, hlt, _, _, _ => by omega
  | fuel + 1, s, hinv, href, hlt, hcb, hv, ht' => by
    have hsc : ScanInv s [] s.wanted := ⟨hinv, href, by simp⟩
    have hscan := passScan_inv mf s.wanted [] s hsc
    have hpv := passScan_preserves_verdict mf by_ c dec s.wanted [] s hsc hcb (by simpa using hv)
    dsimp only [passFuel] at ht' ⊢
    cases hres : passScan mf s [] s.wanted with
    | done s' =>
      rw [hres] at hpv ht'; exact hpv ht'
    | landed sCr cand =>
      rw [hres] at hscan hpv ht'
      obtain ⟨hcr_inv, hcr_ref, hisCand, _, _, _, _, _, hlen⟩ := hscan
      obtain ⟨hvCr, hdepCr⟩ := hpv
      obtain ⟨hinv', href'⟩ := hcr_inv.applyCommitToDb_cons hcr_ref
      have hlen' := applyCommitToDb_wanted_lt hcr_inv hcr_ref hisCand
      simp at hlen
      have hpar := (hcr_inv.ref_pending_valid cand hcr_ref).1
      have hcand_dep : commitDepth cand = commitDepth (dbMain sCr) + 1 := by
        cases cand <;> simp [commitParent] at hpar <;> subst hpar <;> rfl
      have hdb_eq : (applyCommitToDb sCr cand).dbChain = cand :: sCr.dbChain := by
        unfold applyCommitToDb; cases commitTrailer cand <;> rfl
      have hcb' : CandBound c (applyCommitToDb sCr cand) (applyCommitToDb sCr cand).wanted := by
        intro hisC hnotdb
        left
        have hnotOld : c ∉ sCr.dbChain := fun hm => hnotdb (by rw [hdb_eq]; exact List.mem_cons_of_mem _ hm)
        have hle := hdepCr hisC hnotOld
        have hmain' : dbMain (applyCommitToDb sCr cand) = cand := by simp [dbMain, hdb_eq, chainHead]
        rw [hmain', hcand_dep]; exact hle
      have hv' : isVerdictTarget (applyCommitToDb sCr cand) c = true →
          (applyCommitToDb sCr cand).verdicts by_ c = dec := by
        intro htDb
        obtain ⟨_, hcand_or⟩ := hcr_inv.ref_pending_valid cand hcr_ref
        rcases hcand_or with hfalse | ⟨e, he_mem, htr, he_cand⟩
        · rw [hisCand] at hfalse; cases hfalse
        · obtain ⟨pfx, sfx, hw⟩ := List.append_of_mem he_mem
          have hpfx : ∀ y ∈ pfx, y.kind ≠ e.kind := by
            intro y hy hyk
            have hy_mem : y ∈ sCr.wanted := by rw [hw]; simp [hy]
            have hid := hcr_inv.unique_active_kind y hy_mem e he_mem hyk
            have hnd := hcr_inv.wanted_ids_nodup
            rw [hw, List.map_append, List.map_cons, List.nodup_append] at hnd
            exact hnd.2.2 y.id (List.mem_map.2 ⟨y, hy, rfl⟩) e.id (by simp) hid
          have hpop : popEntryByKind e.kind sCr.wanted = (some e, pfx ++ sfx) := by
            rw [hw]; exact popEntryByKind_of_unique rfl hpfx
          have hv_same : (applyCommitToDb sCr cand).verdicts = sCr.verdicts := by
            simp [applyCommitToDb, htr, hpop, he_cand]
          have hw_same : (applyCommitToDb sCr cand).wanted = pfx ++ sfx := by
            simp [applyCommitToDb, htr, hpop]
          rw [hv_same]
          apply hvCr
          unfold isVerdictTarget at htDb ⊢
          cases hc : c with
          | ver _ _ => rfl
          | init | ext _ _ | bogus _ | candLand _ _ _ _ | candRevert _ _ _ | candRollback _ _ _ _ =>
            rw [hc, hdb_eq] at htDb
            simp only [Bool.or_eq_true, List.contains_iff_mem, List.mem_cons] at htDb ⊢
            rcases htDb with (rfl | hdbOld) | hact
            · right; exact List.any_eq_true.2 ⟨e, he_mem, by simp [he_cand]⟩
            · exact Or.inl hdbOld
            · right
              unfold isActiveCand at hact; rw [hw_same] at hact
              obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 hact
              have hyOld : y ∈ sCr.wanted := by
                rw [hw]; simp only [List.mem_append, List.mem_cons] at hy ⊢
                rcases hy with hy | hy <;> simp [hy]
              exact List.any_eq_true.2 ⟨y, hyOld, hyc⟩
      exact passFuel_preserves_verdict mf by_ c dec fuel _ hinv' href' (by omega) hcb' hv' ht'

theorem verdict_idemp (mf : MergeFn) {s : State} (h : Inv s)
    (by_ : CheckName) (c : Commit) (dec : Option Decision) :
    step mf (step mf s (.verdict by_ c dec)) (.verdict by_ c dec) = step mf s (.verdict by_ c dec) := by
  obtain ⟨h1, href1⟩ := reconcile_inv mf h
  obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
  let s1 := pass mf (reconcile mf s)
  let s2 := mutateVerdict by_ c dec s1
  obtain ⟨h3, href3⟩ := mutateVerdict_inv by_ c dec h2 hq2.1
  let s' := pass mf s2
  obtain ⟨h', hq'⟩ := pass_inv mf h3 href3
  change pass mf (mutateVerdict by_ c dec (pass mf (reconcile mf s'))) = s'
  rw [reconcile_eq_of_eq mf hq'.1, pass_of_quiescent mf hq']
  have hmut_noop : mutateVerdict by_ c dec s' = s' := by
    unfold mutateVerdict
    cases ht' : isVerdictTarget s' c
    · simp
    · simp only [ite_true]
      have hcb2 : CandBound c s2 s2.wanted := by
        intro hisC hnotdb
        right
        have hdb2 : s2.dbChain = s1.dbChain := (mutateVerdict_unchanged_db by_ c dec s1).1
        have hw2 : s2.wanted = s1.wanted := by unfold s2 mutateVerdict; split <;> rfl
        have hall : ∀ e ∈ s2.wanted, ∃ ec, e.cand = some ec ∧ ec.base = dbMain s2 := by
          intro e he; rw [hw2] at he
          obtain ⟨⟨ce, hce⟩, _, _⟩ := hq2.2 e he
          exact ⟨{ commit := ce, base := dbMain s1 }, hce, by simp [dbMain, hdb2]⟩
        cases ht1 : isVerdictTarget s1 c
        · exfalso
          have hs2eq : s2 = s1 := by simp [s2, mutateVerdict, ht1]
          have hs'eq : s' = s1 := by simp only [s', hs2eq]; exact pass_of_quiescent mf hq2
          rw [hs'eq, ht1] at ht'; cases ht'
        · unfold isVerdictTarget at ht1
          cases hc : c <;> rw [hc] at hisC <;> simp [Commit.isCand] at hisC
          all_goals
            rw [hc] at ht1 hnotdb
            simp only [Bool.or_eq_true, List.contains_iff_mem] at ht1
            rcases ht1 with hdb | hact
            · exact absurd (hdb2 ▸ hdb) hnotdb
            · obtain ⟨e, he, hec⟩ := List.any_eq_true.1 hact
              obtain ⟨⟨ce, hce⟩, _, _⟩ := hq2.2 e he
              simp only [hce, Option.map_some, beq_iff_eq, Option.some.injEq] at hec
              obtain ⟨hmk, _⟩ := h2.active_cand_wf e he _ hce
              dsimp only at hmk
              refine ⟨?_, hall⟩
              rw [← hec, hmk, mkCand_depth, dbMain, dbMain, hdb2]
      have hv2 : isVerdictTarget s2 c = true → s2.verdicts by_ c = dec := by
        intro ht2
        have hdb2 : s2.dbChain = s1.dbChain := (mutateVerdict_unchanged_db by_ c dec s1).1
        have hw2 : s2.wanted = s1.wanted := by unfold s2 mutateVerdict; split <;> rfl
        have ht1 : isVerdictTarget s1 c = true := by
          unfold isVerdictTarget isActiveCand at ht2 ⊢
          cases c <;> simp [hdb2, hw2] at ht2 ⊢ <;> exact ht2
        simp [s2, mutateVerdict, ht1, setVerdict]
      have hveq : s'.verdicts by_ c = dec :=
        passFuel_preserves_verdict mf by_ c dec (s2.wanted.length + 1) s2 h3 href3
          (Nat.lt_succ_self _) hcb2 hv2 ht'
      have hset := setVerdict_of_eq hveq
      change { s' with verdicts := setVerdict s'.verdicts by_ c dec } = s'
      rw [hset]
  rw [hmut_noop, pass_of_quiescent mf hq']

theorem verdict_crash_retry (mf : MergeFn) {s : State} (h : Inv s)
    (by_ : CheckName) (c : Commit) (dec : Option Decision) (cp : CrashPoint) :
    step mf (stepCrash mf s (.verdict by_ c dec) cp) (.verdict by_ c dec) =
    step mf s (.verdict by_ c dec) := by
  cases cp with
  | passAt idx =>
    obtain ⟨h1, href1⟩ := reconcile_inv mf h
    obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
    obtain ⟨h3, href3⟩ := mutateVerdict_inv by_ c dec h2 hq2.1
    let s2 := mutateVerdict by_ c dec (pass mf (reconcile mf s))
    have hrec : reconcile mf (passCrash mf idx s2) = pass mf s2 :=
      reconcile_passCrash mf idx h3 href3
    have hid := verdict_idemp mf h by_ c dec
    have hq' := (pass_inv mf h3 href3).2
    have hrec' : reconcile mf (pass mf s2) = pass mf s2 := reconcile_eq_of_eq mf hq'.1
    change pass mf (mutateVerdict by_ c dec (pass mf (reconcile mf (passCrash mf idx s2)))) = pass mf s2
    change pass mf (mutateVerdict by_ c dec (pass mf (reconcile mf (pass mf s2)))) = pass mf s2 at hid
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
    exact verdict_idemp mf h by_ c dec

/-- Withdrawing a verdict (`decision = null`) twice yields the exact same state as doing it once. -/
theorem verdict_clear_idemp (mf : MergeFn) {s : State} (h : Inv s)
    (by_ : CheckName) (c : Commit) :
    step mf (step mf s (.verdict by_ c none)) (.verdict by_ c none) =
    step mf s (.verdict by_ c none) :=
  verdict_idemp mf h by_ c none

/-- Crashing during a verdict withdrawal and retrying yields the exact same state as not crashing. -/
theorem verdict_clear_crash_retry (mf : MergeFn) {s : State} (h : Inv s)
    (by_ : CheckName) (c : Commit) (cp : CrashPoint) :
    step mf (stepCrash mf s (.verdict by_ c none) cp) (.verdict by_ c none) =
    step mf s (.verdict by_ c none) :=
  verdict_crash_retry mf h by_ c none cp

end QueueV3
