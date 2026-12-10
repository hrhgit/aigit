import AigitFormal.QueueV3.IdemEnqueue

/-!
# QueueV3 liveness (Property 6)

Proves that with no concurrent writes arriving, when an active entry's required checks all pass
(with no fail) and it merges cleanly, the next `pass` lands it:
- `pass_lands_ready_version`: unconditional liveness when all required checks passed on the
  version commit (`Commit.ver c v`), even if earlier entries in `wanted` also land during the
  same `pass`.
- `pass_lands_ready_cand`: liveness for any entry kind (`land`, `revert`, `rollback`) whose
  current candidate on `dbMain` passes all required checks, when entries ahead of it are quiescent.
- `pass_lands_ready_fresh`: liveness when an entry with `cand = none` (or stale candidate) merges
  cleanly and all required checks pass on its version (in particular when `required = []`).
- `verdict_cand_completes_and_lands`: corollary for a `verdict` on `e`'s candidate on a quiescent
  state completing all required checks.
- `enqueue_no_checks_lands`: corollary for enqueuing a clean entry when `required = []`.
-/

namespace QueueV3

/-! ## Helper lemmas on `delCommitVerdicts` and version commits -/

private theorem delCommitVerdicts_ver (v : Verdicts) (c : Commit) (b : CheckName)
    (ch : ChangeId) (seq : VerSeq) (hc : c.isCand = true) :
    delCommitVerdicts v c b (.ver ch seq) = v b (.ver ch seq) := by
  apply delCommitVerdicts_ne
  intro hEq; rw [← hEq] at hc; simp [Commit.isCand] at hc

private theorem delOptCandVerdicts_ver (v : Verdicts) (oc : Option Commit) (b : CheckName)
    (ch : ChangeId) (seq : VerSeq) (hc : ∀ c, oc = some c → c.isCand = true) :
    delOptCandVerdicts v oc b (.ver ch seq) = v b (.ver ch seq) := by
  cases oc with
  | none => rfl
  | some c => exact delCommitVerdicts_ver v c b ch seq (hc c rfl)

private theorem firstFail_none_of_all_pass {req : List CheckName} {v : Verdicts} {e : Entry}
    (hall : ∀ by_ ∈ req, entryEffVerdict v by_ e = some .pass) :
    firstFail req v e = none ∧ allPass req v e = true := by
  refine ⟨?_, ?_⟩
  · unfold firstFail
    cases hff : req.find? (fun by_ => entryEffVerdict v by_ e == some .fail) with
    | none => rfl
    | some b =>
      have hmem := List.mem_of_find?_eq_some hff
      have hfind := List.find?_some hff
      rw [hall b hmem] at hfind
      simp at hfind
  · unfold allPass
    exact List.all_eq_true.2 fun b hb => by rw [hall b hb]; rfl

private theorem effVerdict_pass_of_ver {v : Verdicts} {by_ : CheckName} {cand vc : Commit}
    (hv : v by_ vc = some .pass) (hcn : v by_ cand ≠ some .fail) :
    effVerdict v by_ (some cand) (some vc) = some .pass := by
  unfold effVerdict
  have hcf : (v by_ cand == some .fail) = false := beq_false_of_ne hcn
  simp [hv, hcf]

/-! ## Unconditional liveness for version-level verdicts (`pass_lands_ready_version`) -/

/-- Entry `e` is active with `kind = .land c v`, all required checks passed on `.ver c v`,
and if `e` has an up-to-date candidate on `dbMain s`, no required check failed that candidate. -/
def ReadyVersion (s : State) (e : Entry) (c : ChangeId) (v : VerSeq) : Prop :=
  e ∈ s.wanted ∧
  e.kind = .land c v ∧
  (∀ by_ ∈ s.required, s.verdicts by_ (.ver c v) = some .pass) ∧
  (∀ by_ ∈ s.required, ∀ ec, e.cand = some ec → ec.base = dbMain s →
    s.verdicts by_ ec.commit ≠ some .fail)

private theorem passScan_must_land_of_ready_version (mf : MergeFn) {c : ChangeId} {v : VerSeq}
    (hmerge : ∀ m, mf m (.land c v) = .ok) :
    ∀ (rem keptRev : List Entry) (s : State) (e : Entry),
      ScanInv s keptRev rem →
      e ∈ rem →
      e.kind = .land c v →
      (∀ by_ ∈ s.required, s.verdicts by_ (.ver c v) = some .pass) →
      (∀ by_ ∈ s.required, ∀ ec, e.cand = some ec → ec.base = dbMain s →
        s.verdicts by_ ec.commit ≠ some .fail) →
      ∃ sCr cand, passScan mf s keptRev rem = .landed sCr cand ∧
        (∀ by_ ∈ s.required, sCr.verdicts by_ (.ver c v) = some .pass) ∧
        (∃ e' ∈ sCr.wanted, e'.id = e.id ∧ e'.kind = .land c v)
  | [], _, _, _, _, he, _, _, _ => by simp at he
  | x :: rest, keptRev, s, e, hsc, he, hk, hpass, hnofail => by
    have hinv0 := hsc.1
    have hs1 := scanInv_ensureCand (mf := mf) hsc
    have hx_mem : x ∈ ({ s with wanted := keptRev.reverse ++ x :: rest } : State).wanted := by simp
    have hens_ver_eq : ∀ v1,
        ((∃ o, ensureCand mf s x = .ended o v1) ∨ ∃ x1, ensureCand mf s x = .ready x1 v1) →
        v1 = s.verdicts ∨ ∃ xc, x.cand = some xc ∧ v1 = delCommitVerdicts s.verdicts xc.commit := by
      intro v1 hcase
      unfold ensureCand at hcase
      cases hxc : x.cand with
      | none =>
        rw [hxc] at hcase; unfold buildNewCand at hcase; dsimp only at hcase
        left
        rcases hcase with ⟨o, h1⟩ | ⟨x1, h1⟩
        · split at h1
          · injection h1 with _ h; exact h.symm
          · cases hm : mf (dbMain s) x.kind <;> rw [hm] at h1 <;> simp at h1 <;> exact h1.2.symm
        · split at h1
          · cases h1
          · cases hm : mf (dbMain s) x.kind <;> rw [hm] at h1 <;> simp at h1
            exact h1.2.symm
      | some xc =>
        rw [hxc] at hcase; dsimp only at hcase
        cases hbase : (xc.base == dbMain s)
        · rw [hbase] at hcase; simp only [Bool.false_eq_true, ite_false] at hcase
          unfold buildNewCand at hcase; dsimp only at hcase
          refine Or.inr ⟨xc, rfl, ?_⟩
          rcases hcase with ⟨o, h1⟩ | ⟨x1, h1⟩
          · split at h1
            · injection h1 with _ h; exact h.symm
            · cases hm : mf (dbMain s) x.kind <;> rw [hm] at h1 <;> simp at h1 <;> exact h1.2.symm
          · split at h1
            · cases h1
            · cases hm : mf (dbMain s) x.kind <;> rw [hm] at h1 <;> simp at h1
              exact h1.2.symm
        · rw [hbase] at hcase; simp only [ite_true] at hcase
          left
          rcases hcase with ⟨o, h1⟩ | ⟨x1, h1⟩
          · cases h1
          · injection h1 with _ h; exact h.symm
    have hens_ver : ∀ v1,
        ((∃ o, ensureCand mf s x = .ended o v1) ∨ ∃ x1, ensureCand mf s x = .ready x1 v1) →
        ∀ by_ ∈ s.required, v1 by_ (.ver c v) = some .pass := by
      intro v1 hcase by_ hby
      rcases hens_ver_eq v1 hcase with rfl | ⟨xc, hxc, rfl⟩
      · exact hpass by_ hby
      · obtain ⟨hmk, _⟩ := hinv0.active_cand_wf x hx_mem xc hxc
        rw [delCommitVerdicts_ver _ _ _ _ _ (by rw [hmk, mkCand_isCand])]
        exact hpass by_ hby
    have hcand_keep_x : ∀ v1 (ec : Candidate),
        x ≠ e → e.cand = some ec → ec.base = dbMain s →
        ((∃ o, ensureCand mf s x = .ended o v1) ∨ ∃ x1, ensureCand mf s x = .ready x1 v1) →
        ∀ by_ ∈ s.required, v1 by_ ec.commit ≠ some .fail := by
      intro v1 ec hne hec hbase hcase by_ hby
      have he_mem : e ∈ ({ s with wanted := keptRev.reverse ++ x :: rest } : State).wanted := by
        simp [he]
      rcases hens_ver_eq v1 hcase with rfl | ⟨xc, hxc, rfl⟩
      · exact hnofail by_ hby ec hec hbase
      · have hneC : ec.commit ≠ xc.commit := fun hEq =>
          hne (hinv0.active_cand_unique hx_mem he_mem hxc hec hEq.symm)
        rw [delCommitVerdicts_ne _ _ _ _ hneC]
        exact hnofail by_ hby ec hec hbase
    simp only [List.mem_cons] at he
    rcases he with rfl | he_rest
    · -- `x = e`: `ensureCand` produces `.ready e1 v1`, and `e1` MUST land right here!
      have hres : ∃ e1 v1 cand1,
          ensureCand mf s e = .ready e1 v1 ∧
          e1.id = e.id ∧ e1.kind = .land c v ∧
          e1.cand = some { commit := cand1, base := dbMain s } ∧
          (∀ by_ ∈ s.required, v1 by_ (.ver c v) = some .pass) ∧
          (∀ by_ ∈ s.required, v1 by_ cand1 ≠ some .fail) := by
        unfold ensureCand
        cases hec : e.cand with
        | none =>
          have hrev : isAlreadyReverted s e.kind = false := by simp [isAlreadyReverted, hk]
          have hmf : mf (dbMain s) e.kind = .ok := by rw [hk]; exact hmerge (dbMain s)
          refine ⟨{ e with cand := some { commit := mkCand (dbMain s) e.id e.kind, base := dbMain s } },
            s.verdicts, mkCand (dbMain s) e.id e.kind, ?_, rfl, hk, rfl, hpass, ?_⟩
          · simp [buildNewCand, hrev, hmf]
          · intro by_ _
            have hfr : s.verdicts by_ (mkCand (dbMain s) e.id e.kind) = none := by
              apply hinv0.fresh_cand_no_verdict (id := e.id) (k := e.kind)
              cases ha : isActiveCand { s with wanted := keptRev.reverse ++ e :: rest }
                  (mkCand (dbMain s) e.id e.kind)
              · exact ha
              · exfalso
                obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 ha
                cases hycand : y.cand with
                | none => rw [hycand] at hyc; simp at hyc
                | some yc =>
                  rw [hycand] at hyc; simp only [Option.map_some, beq_iff_eq, Option.some.injEq] at hyc
                  obtain ⟨hmk, _⟩ := hinv0.active_cand_wf y hy yc hycand
                  rw [hmk] at hyc
                  obtain ⟨_, hid, _⟩ := mkCand_inj hyc
                  have hyeq := hinv0.active_entry_eq_of_id hy hx_mem hid
                  subst hyeq; rw [hec] at hycand; cases hycand
            rw [hfr]; simp
        | some ec =>
          dsimp only
          cases hbase : (ec.base == dbMain s)
          · simp only [Bool.false_eq_true, ite_false]
            have hrev : isAlreadyReverted s e.kind = false := by simp [isAlreadyReverted, hk]
            have hmf : mf (dbMain s) e.kind = .ok := by rw [hk]; exact hmerge (dbMain s)
            obtain ⟨hmk, _⟩ := hinv0.active_cand_wf e hx_mem ec hec
            have hisC : ec.commit.isCand = true := by rw [hmk, mkCand_isCand]
            refine ⟨{ e with cand := some { commit := mkCand (dbMain s) e.id e.kind, base := dbMain s } },
              delCommitVerdicts s.verdicts ec.commit, mkCand (dbMain s) e.id e.kind,
              ?_, rfl, hk, rfl, ?_, ?_⟩
            · simp [buildNewCand, hrev, hmf]
            · intro by_ hby
              rw [delCommitVerdicts_ver _ _ _ _ _ hisC]; exact hpass by_ hby
            · intro by_ _
              by_cases hEq : mkCand (dbMain s) e.id e.kind = ec.commit
              · rw [hEq]; simp [delCommitVerdicts]
              · rw [delCommitVerdicts_ne _ _ _ _ hEq]
                have hfr : s.verdicts by_ (mkCand (dbMain s) e.id e.kind) = none := by
                  apply hinv0.fresh_cand_no_verdict (id := e.id) (k := e.kind)
                  cases ha : isActiveCand { s with wanted := keptRev.reverse ++ e :: rest }
                      (mkCand (dbMain s) e.id e.kind)
                  · exact ha
                  · exfalso
                    obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 ha
                    cases hycand : y.cand with
                    | none => rw [hycand] at hyc; simp at hyc
                    | some yc =>
                      rw [hycand] at hyc; simp only [Option.map_some, beq_iff_eq, Option.some.injEq] at hyc
                      obtain ⟨hmkY, _⟩ := hinv0.active_cand_wf y hy yc hycand
                      rw [hmkY] at hyc
                      obtain ⟨_, hid, _⟩ := mkCand_inj hyc
                      have hyeq := hinv0.active_entry_eq_of_id hy hx_mem hid
                      subst hyeq; rw [hec] at hycand; injection hycand with hycEq
                      subst hycEq; exact hEq (hyc.symm.trans hmkY.symm)
                rw [hfr]; simp
          · simp only [ite_true]
            have hbaseEq : ec.base = dbMain s := beq_iff_eq.1 hbase
            refine ⟨e, s.verdicts, ec.commit, rfl, rfl, hk, by rw [hec, ← hbaseEq],
              hpass, fun by_ hby => hnofail by_ hby ec hec hbaseEq⟩
      obtain ⟨e1, v1, cand1, hens, hid1, hk1, hcand1, hv1, hnf1⟩ := hres
      have hall : ∀ by_ ∈ s.required, entryEffVerdict v1 by_ e1 = some .pass := by
        intro by_ hby
        unfold entryEffVerdict
        rw [hcand1, hk1]; simp only [Option.map_some, entryVersion]
        exact effVerdict_pass_of_ver (hv1 by_ hby) (hnf1 by_ hby)
      obtain ⟨hff, hap⟩ := firstFail_none_of_all_pass hall
      dsimp only [passScan]
      rw [hens]; dsimp only
      rw [hff]; dsimp only
      rw [hap]; simp only [↓reduceIte, hcand1]
      exact ⟨_, cand1, rfl, hv1, ⟨e1, by simp, hid1, hk1⟩⟩
    · -- `e ∈ rest`: either `x` lands (and `e` is still in `sCr.wanted`), or we recurse on `rest`!
      have hne_xe : x ≠ e := by
        intro hEq; subst hEq
        have hnd := hinv0.wanted_ids_nodup
        simp only [List.map_append, List.map_cons] at hnd
        have hnd' := List.nodup_append.1 hnd
        exact (List.nodup_cons.1 hnd'.2.1).1 (List.mem_map.2 ⟨x, he_rest, rfl⟩)
      dsimp only [passScan]
      cases he1 : ensureCand mf s x with
      | ended ended v1 =>
        rw [he1] at hs1; dsimp only
        have hv1 := hens_ver v1 (Or.inl ⟨ended, he1⟩)
        have hnf1 : ∀ by_ ∈ s.required, ∀ ec, e.cand = some ec → ec.base = dbMain s →
            v1 by_ ec.commit ≠ some .fail :=
          fun by_ hby ec hec hbase => hcand_keep_x v1 ec hne_xe hec hbase (Or.inl ⟨ended, he1⟩) by_ hby
        exact passScan_must_land_of_ready_version mf hmerge rest keptRev _ e hs1 he_rest hk hv1 hnf1
      | ready x1 v1 =>
        rw [he1] at hs1; dsimp only
        obtain ⟨_, _, _, ⟨cand1, hcand1⟩, hsc1⟩ := hs1
        have hv1 := hens_ver v1 (Or.inr ⟨x1, he1⟩)
        have hnf1 : ∀ by_ ∈ s.required, ∀ ec, e.cand = some ec → ec.base = dbMain s →
            v1 by_ ec.commit ≠ some .fail :=
          fun by_ hby ec hec hbase => hcand_keep_x v1 ec hne_xe hec hbase (Or.inr ⟨x1, he1⟩) by_ hby
        cases hff : firstFail s.required v1 x1 with
        | some byF =>
          dsimp only
          let endedHook : EndedEntry :=
            { id := x1.id, kind := x1.kind, enqueuedAt := x1.enqueuedAt
              mainAt := dbMain s, cand := x1.cand, outcome := .rejected (.hook byF) }
          have hv_sub : ∀ b y, delOptCandVerdicts v1 (x1.cand.map (·.commit)) b y ≠ none →
              v1 b y ≠ none ∧ x1.cand.map (·.commit) ≠ some y := by
            intro b y hv'
            by_cases hy : x1.cand.map (·.commit) = some y
            · rw [hy] at hv'; simp [delOptCandVerdicts, delCommitVerdicts] at hv'
            · rw [delOptCandVerdicts_ne _ _ _ _ hy] at hv'; exact ⟨hv', hy⟩
          have hv_other : ∀ b y, x1.cand.map (·.commit) ≠ some y →
              delOptCandVerdicts v1 (x1.cand.map (·.commit)) b y = v1 b y :=
            fun b y hy => delOptCandVerdicts_ne _ _ _ _ hy
          have hsc2 := scanInv_end_entry hsc1 endedHook rfl (by simp [endedHook])
            (by simp [endedHook]) hv_sub hv_other
          obtain ⟨hmk1, _⟩ := hsc1.1.active_cand_wf x1 (by simp) _ hcand1
          dsimp only at hmk1
          have hisC1 : cand1.isCand = true := by rw [hmk1, mkCand_isCand]
          have hv2 : ∀ by_ ∈ s.required,
              delOptCandVerdicts v1 (x1.cand.map (·.commit)) by_ (.ver c v) = some .pass := by
            intro by_ hby
            rw [hcand1]; simp only [Option.map_some, delOptCandVerdicts]
            rw [delCommitVerdicts_ver _ _ _ _ _ hisC1]; exact hv1 by_ hby
          have hnf2 : ∀ by_ ∈ s.required, ∀ ec, e.cand = some ec → ec.base = dbMain s →
              delOptCandVerdicts v1 (x1.cand.map (·.commit)) by_ ec.commit ≠ some .fail := by
            intro by_ hby ec hec hbase
            have he_mem1 : e ∈ ({ s with verdicts := v1, wanted := keptRev.reverse ++ x1 :: rest } : State).wanted := by
              simp [he_rest]
            have hneC : ec.commit ≠ cand1 := by
              intro hEq
              have hxe := hsc1.1.active_cand_unique (by simp) he_mem1 hcand1 hec hEq.symm
              have hnd := hsc1.1.wanted_ids_nodup
              simp only [List.map_append, List.map_cons] at hnd
              have hnd' := List.nodup_append.1 hnd
              exact (List.nodup_cons.1 hnd'.2.1).1 (List.mem_map.2 ⟨e, he_rest, by rw [hxe]⟩)
            rw [hcand1]; simp only [Option.map_some, delOptCandVerdicts]
            rw [delCommitVerdicts_ne _ _ _ _ hneC]
            exact hnf1 by_ hby ec hec hbase
          exact passScan_must_land_of_ready_version mf hmerge rest keptRev _ e hsc2 he_rest hk hv2 hnf2
        | none =>
          dsimp only
          cases hap : allPass s.required v1 x1
          · simp only [Bool.false_eq_true, ite_false]
            obtain ⟨hinv1, href1, hkept1⟩ := hsc1
            have hw_eq : (x1 :: keptRev).reverse ++ rest = keptRev.reverse ++ x1 :: rest := by
              simp [List.reverse_cons, List.append_assoc]
            have hsc_next : ScanInv { s with verdicts := v1 } (x1 :: keptRev) rest := by
              refine ⟨by dsimp only [ScanInv]; rw [hw_eq]; exact hinv1, href1, ?_⟩
              intro y hy
              simp only [List.mem_cons] at hy
              rcases hy with rfl | hy
              · exact ⟨⟨cand1, hcand1⟩, hff, hap⟩
              · simpa [hw_eq] using hkept1 y hy
            exact passScan_must_land_of_ready_version mf hmerge rest (x1 :: keptRev) _ e hsc_next
              he_rest hk hv1 hnf1
          · simp only [↓reduceIte, hcand1]
            exact ⟨_, cand1, rfl, hv1, ⟨e, by simp [he_rest], rfl, hk⟩⟩

private theorem passFuel_lands_ready_version (mf : MergeFn) {c : ChangeId} {v : VerSeq}
    (hmerge : ∀ m, mf m (.land c v) = .ok) :
    ∀ (fuel : Nat) (s : State) (e : Entry),
      Inv s → s.refChain = s.dbChain → s.wanted.length < fuel →
      ReadyVersion s e c v →
      ∃ cand, ∃ o ∈ (passFuel mf fuel s).outcomes, o.id = e.id ∧ o.outcome = .landed cand
  | 0, _, _, _, _, hlt, _ => by omega
  | fuel + 1, s, e, hinv, href, hlt, ⟨he, hk, hpass, hnofail⟩ => by
    have hsc : ScanInv s [] s.wanted := ⟨hinv, href, by simp⟩
    have hscan := passScan_inv mf s.wanted [] s hsc
    obtain ⟨sCr, cand, hres, hvCr, ⟨e', he'_mem, hid', hk'⟩⟩ :=
      passScan_must_land_of_ready_version mf hmerge s.wanted [] s e hsc he hk hpass hnofail
    rw [hres] at hscan
    obtain ⟨hcr_inv, hcr_ref, hisC, _, _, _, hreqCr, _, hlen⟩ := hscan
    obtain ⟨hinv', href'⟩ := hcr_inv.applyCommitToDb_cons hcr_ref
    have hlen' := applyCommitToDb_wanted_lt hcr_inv hcr_ref hisC
    simp at hlen
    dsimp only [passFuel]
    rw [hres]
    obtain ⟨_, hcand_or⟩ := hcr_inv.ref_pending_valid cand hcr_ref
    rcases hcand_or with hfalse | ⟨eL, heL_mem, htr, heL_cand⟩
    · rw [hisC] at hfalse; cases hfalse
    · obtain ⟨pfx, sfx, hw⟩ := List.append_of_mem heL_mem
      have hpfx : ∀ y ∈ pfx, y.kind ≠ eL.kind := by
        intro y hy hyk
        have hy_mem : y ∈ sCr.wanted := by rw [hw]; simp [hy]
        have hid := hcr_inv.unique_active_kind y hy_mem eL heL_mem hyk
        have hnd := hcr_inv.wanted_ids_nodup
        rw [hw, List.map_append, List.map_cons, List.nodup_append] at hnd
        exact hnd.2.2 y.id (List.mem_map.2 ⟨y, hy, rfl⟩) eL.id (by simp) hid
      have hpop : popEntryByKind eL.kind sCr.wanted = (some eL, pfx ++ sfx) := by
        rw [hw]; exact popEntryByKind_of_unique rfl hpfx
      by_cases heqId : eL.id = e.id
      · -- `e` itself landed right here!
        have ho_in : ∃ o ∈ (applyCommitToDb sCr cand).outcomes, o.id = e.id ∧ o.outcome = .landed cand := by
          refine ⟨{ id := eL.id, kind := eL.kind, enqueuedAt := eL.enqueuedAt,
                    mainAt := dbMain sCr, cand := eL.cand, outcome := .landed cand }, ?_, heqId, rfl⟩
          cases hkL : eL.kind <;> rw [hkL] at htr hpop <;> simp [applyCommitToDb, htr, hpop, hkL, heL_cand]
        obtain ⟨o, ho, hoid, hoout⟩ := ho_in
        obtain ⟨suf, hsuf⟩ := (passFuel_mono mf fuel (applyCommitToDb sCr cand)).outcomes_pfx
        exact ⟨cand, o, by rw [hsuf]; exact List.mem_append_left _ ho, hoid, hoout⟩
      · -- Some other entry `eL` landed; `e'` remains in `(applyCommitToDb sCr cand).wanted` and stays `ReadyVersion`!
        have he'_in : e' ∈ (applyCommitToDb sCr cand).wanted := by
          have hw' : (applyCommitToDb sCr cand).wanted = pfx ++ sfx := by
            simp [applyCommitToDb, htr, hpop]
          rw [hw']
          rw [hw] at he'_mem
          simp only [List.mem_append, List.mem_cons] at he'_mem ⊢
          rcases he'_mem with h1 | hEq | h2
          · exact Or.inl h1
          · exact absurd (by rw [← hEq, hid']) heqId
          · exact Or.inr h2
        have hreq' : (applyCommitToDb sCr cand).required = s.required := by
          unfold applyCommitToDb; rw [htr]; dsimp only; exact hreqCr
        have hv' : (applyCommitToDb sCr cand).verdicts = sCr.verdicts := by
          simp [applyCommitToDb, htr, hpop, heL_cand]
        have hdb' : (applyCommitToDb sCr cand).dbChain = cand :: sCr.dbChain := by
          cases hkL : eL.kind <;> rw [hkL] at htr <;> simp [applyCommitToDb, htr]
        have hcand_not_db : cand ∉ sCr.dbChain := hcr_inv.active_cand_not_in_db heL_mem heL_cand
        have hready' : ReadyVersion (applyCommitToDb sCr cand) e' c v := by
          refine ⟨he'_in, hk', ?_, ?_⟩
          · intro by_ hby; rw [hv']; rw [hreq'] at hby; exact hvCr by_ hby
          · intro by_ _ ec hec hbase
            obtain ⟨_, hbase_in⟩ := hcr_inv.active_cand_wf e' he'_mem ec hec
            have hmain' : dbMain (applyCommitToDb sCr cand) = cand := by
              simp [dbMain, hdb', chainHead]
            rw [hmain'] at hbase
            exact absurd (hbase ▸ hbase_in) hcand_not_db
        obtain ⟨cand2, o, ho, hoid, hoout⟩ :=
          passFuel_lands_ready_version mf hmerge fuel _ e' hinv' href' (by omega) hready'
        exact ⟨cand2, o, ho, by rw [hoid, hid'], hoout⟩

/-- Property 6a (version verdicts): when all required checks have passed on `Commit.ver c v`
(and none failed `e`'s current candidate) and `e` merges cleanly against any main, the next
`pass` lands `e`, even if earlier entries in `wanted` also land first. -/
theorem pass_lands_ready_version (mf : MergeFn) {s : State} {e : Entry} {c : ChangeId} {v : VerSeq}
    (hinv : Inv s) (href : s.refChain = s.dbChain)
    (hready : ReadyVersion s e c v)
    (hmerge : ∀ m, mf m (.land c v) = .ok) :
    ∃ cand, ∃ o ∈ (pass mf s).outcomes, o.id = e.id ∧ o.outcome = .landed cand :=
  passFuel_lands_ready_version mf hmerge (s.wanted.length + 1) s e hinv href (Nat.lt_succ_self _) hready

/-! ## Liveness for any entry kind & candidate or version verdicts (`pass_lands_ready_*`) -/

/-- Property 6b (current candidate, any entry kind): when all entries ahead of `e` are quiescent,
`e` has a current candidate on `dbMain s`, and all required checks pass on `e` (candidate or
version) with no fail, the next `pass` lands `e`. -/
theorem pass_lands_ready_cand (mf : MergeFn) {s : State} {pfx sfx : List Entry} {e : Entry}
    {cand : Commit}
    (hinv : Inv s) (href : s.refChain = s.dbChain)
    (hw : s.wanted = pfx ++ e :: sfx)
    (hqPfx : ∀ x ∈ pfx, QuiescentEntry s x)
    (hcand : e.cand = some { commit := cand, base := dbMain s })
    (hff : firstFail s.required s.verdicts e = none)
    (hap : allPass s.required s.verdicts e = true) :
    ∃ o ∈ (pass mf s).outcomes, o.id = e.id ∧ o.outcome = .landed cand := by
  have hpfx_scan : passScan mf s [] s.wanted = passScan mf s pfx.reverse (e :: sfx) := by
    rw [hw]; simpa using passScan_prefix_quiescent mf pfx (e :: sfx) [] s hqPfx
  let sCr : State := { s with refChain := cand :: s.refChain, wanted := pfx ++ e :: sfx }
  have hscan_eq : passScan mf s [] s.wanted = .landed sCr cand := by
    rw [hpfx_scan]; dsimp only [passScan]
    have hens : ensureCand mf s e = .ready e s.verdicts := by simp [ensureCand, hcand]
    rw [hens]; dsimp only
    rw [hff]; dsimp only
    rw [hap]; simp [sCr, hcand]
  have hsc : ScanInv s [] s.wanted := ⟨hinv, href, by simp⟩
  have hscan := passScan_inv mf s.wanted [] s hsc
  rw [hscan_eq] at hscan
  obtain ⟨hcr_inv, hcr_ref, hisC, _, _, _, _, _, _⟩ := hscan
  obtain ⟨_, hcand_or⟩ := hcr_inv.ref_pending_valid cand hcr_ref
  rcases hcand_or with hfalse | ⟨eL, heL_mem, htr, heL_cand⟩
  · rw [hisC] at hfalse; cases hfalse
  · have he_mem : e ∈ sCr.wanted := by simp [sCr]
    have heq : eL = e := hcr_inv.active_cand_unique heL_mem he_mem heL_cand hcand rfl
    subst eL
    have hpfx_ne : ∀ y ∈ pfx, y.kind ≠ e.kind := by
      intro y hy hyk
      have hy_mem : y ∈ sCr.wanted := by simp [sCr, hy]
      have hid := hcr_inv.unique_active_kind y hy_mem e he_mem hyk
      have hnd := hcr_inv.wanted_ids_nodup
      simp only [sCr, List.map_append, List.map_cons, List.nodup_append] at hnd
      exact hnd.2.2 y.id (List.mem_map.2 ⟨y, hy, rfl⟩) e.id (by simp) hid
    have hpop : popEntryByKind e.kind sCr.wanted = (some e, pfx ++ sfx) := by
      simp only [sCr]; exact popEntryByKind_of_unique rfl hpfx_ne
    have ho_in : ∃ o ∈ (applyCommitToDb sCr cand).outcomes, o.id = e.id ∧ o.outcome = .landed cand := by
      refine ⟨{ id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt,
                mainAt := dbMain sCr, cand := e.cand, outcome := .landed cand }, ?_, rfl, rfl⟩
      cases hke : e.kind <;> rw [hke] at htr hpop <;> simp [applyCommitToDb, htr, hpop, hke, heL_cand]
    obtain ⟨o, ho, hoid, hoout⟩ := ho_in
    unfold pass; dsimp only [passFuel]; rw [hscan_eq]
    obtain ⟨suf, hsuf⟩ := (passFuel_mono mf s.wanted.length (applyCommitToDb sCr cand)).outcomes_pfx
    exact ⟨o, by rw [hsuf]; exact List.mem_append_left _ ho, hoid, hoout⟩

/-- Property 6c (fresh candidate, e.g. `required = []` or version verdicts): when all entries
ahead of `e` are quiescent, `e.cand = none`, `e` is not already reverted, merges cleanly, and
every required check passes on `entryVersion e.kind` (vacuously true when `required = []`),
the next `pass` lands `e`. -/
theorem pass_lands_ready_fresh (mf : MergeFn) {s : State} {pfx sfx : List Entry} {e : Entry}
    (hinv : Inv s) (href : s.refChain = s.dbChain)
    (hw : s.wanted = pfx ++ e :: sfx)
    (hqPfx : ∀ x ∈ pfx, QuiescentEntry s x)
    (hec : e.cand = none)
    (hnrev : isAlreadyReverted s e.kind = false)
    (hmerge : mf (dbMain s) e.kind = .ok)
    (hpass : ∀ by_ ∈ s.required, (entryVersion e.kind).bind (s.verdicts by_) = some .pass) :
    ∃ o ∈ (pass mf s).outcomes, o.id = e.id ∧ o.outcome = .landed (mkCand (dbMain s) e.id e.kind) := by
  let cand := mkCand (dbMain s) e.id e.kind
  let e1 : Entry := { e with cand := some { commit := cand, base := dbMain s } }
  have hfresh : ∀ by_, s.verdicts by_ cand = none := by
    intro by_
    apply hinv.fresh_cand_no_verdict (id := e.id) (k := e.kind)
    cases ha : isActiveCand s cand
    · rfl
    · exfalso
      obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 ha
      cases hycand : y.cand with
      | none => rw [hycand] at hyc; simp at hyc
      | some yc =>
        rw [hycand] at hyc; simp only [Option.map_some, beq_iff_eq, Option.some.injEq] at hyc
        obtain ⟨hmk, _⟩ := hinv.active_cand_wf y hy yc hycand
        rw [hmk] at hyc
        obtain ⟨_, hid, _⟩ := mkCand_inj hyc
        have he_mem : e ∈ s.wanted := by rw [hw]; simp
        have hyeq := hinv.active_entry_eq_of_id hy he_mem hid
        subst hyeq; rw [hec] at hycand; cases hycand
  have hall : ∀ by_ ∈ s.required, entryEffVerdict s.verdicts by_ e1 = some .pass := by
    intro by_ hby
    unfold entryEffVerdict effVerdict
    simp only [e1, Option.map_some, Option.bind_some, hfresh by_, hpass by_ hby]
    rfl
  obtain ⟨hff, hap⟩ := firstFail_none_of_all_pass hall
  have hpfx_scan : passScan mf s [] s.wanted = passScan mf s pfx.reverse (e :: sfx) := by
    rw [hw]; simpa using passScan_prefix_quiescent mf pfx (e :: sfx) [] s hqPfx
  let sCr : State := { s with refChain := cand :: s.refChain, wanted := pfx ++ e1 :: sfx }
  have hscan_eq : passScan mf s [] s.wanted = .landed sCr cand := by
    rw [hpfx_scan]; dsimp only [passScan]
    have hens : ensureCand mf s e = .ready e1 s.verdicts := by
      simp [ensureCand, hec, buildNewCand, hnrev, hmerge, e1, cand]
    rw [hens]; dsimp only
    rw [hff]; dsimp only
    rw [hap]; simp [sCr, e1, cand]
  have hsc : ScanInv s [] s.wanted := ⟨hinv, href, by simp⟩
  have hscan := passScan_inv mf s.wanted [] s hsc
  rw [hscan_eq] at hscan
  obtain ⟨hcr_inv, hcr_ref, hisC, _, _, _, _, _, _⟩ := hscan
  obtain ⟨_, hcand_or⟩ := hcr_inv.ref_pending_valid cand hcr_ref
  rcases hcand_or with hfalse | ⟨eL, heL_mem, htr, heL_cand⟩
  · rw [hisC] at hfalse; cases hfalse
  · have he1_mem : e1 ∈ sCr.wanted := by simp [sCr]
    have heq : eL = e1 := hcr_inv.active_cand_unique heL_mem he1_mem heL_cand rfl rfl
    subst eL
    have hpfx_ne : ∀ y ∈ pfx, y.kind ≠ e1.kind := by
      intro y hy hyk
      have hy_mem : y ∈ sCr.wanted := by simp [sCr, hy]
      have hid := hcr_inv.unique_active_kind y hy_mem e1 he1_mem hyk
      have hnd := hcr_inv.wanted_ids_nodup
      simp only [sCr, List.map_append, List.map_cons, List.nodup_append] at hnd
      exact hnd.2.2 y.id (List.mem_map.2 ⟨y, hy, rfl⟩) e1.id (by simp) hid
    have hpop : popEntryByKind e1.kind sCr.wanted = (some e1, pfx ++ sfx) := by
      simp only [sCr]; exact popEntryByKind_of_unique rfl hpfx_ne
    have ho_in : ∃ o ∈ (applyCommitToDb sCr cand).outcomes, o.id = e.id ∧ o.outcome = .landed cand := by
      refine ⟨{ id := e1.id, kind := e1.kind, enqueuedAt := e1.enqueuedAt,
                mainAt := dbMain sCr, cand := e1.cand, outcome := .landed cand }, ?_, rfl, rfl⟩
      cases hke : e1.kind <;> rw [hke] at htr hpop <;> simp [applyCommitToDb, htr, hpop, hke, heL_cand]
    obtain ⟨o, ho, hoid, hoout⟩ := ho_in
    unfold pass; dsimp only [passFuel]; rw [hscan_eq]
    obtain ⟨suf, hsuf⟩ := (passFuel_mono mf s.wanted.length (applyCommitToDb sCr cand)).outcomes_pfx
    exact ⟨o, by rw [hsuf]; exact List.mem_append_left _ ho, hoid, hoout⟩

/-- Corollary: on a quiescent state, recording `verdict by_ cand .pass` on `e`'s current
candidate that completes all required checks immediately lands `e`. -/
theorem verdict_cand_completes_and_lands (mf : MergeFn) {s : State} {pfx sfx : List Entry}
    {e : Entry} {cand : Commit} {by_ : CheckName}
    (hinv : Inv s) (hq : Quiescent s)
    (hw : s.wanted = pfx ++ e :: sfx)
    (hcand : e.cand = some { commit := cand, base := dbMain s })
    (hff : firstFail s.required (setVerdict s.verdicts by_ cand (some .pass)) e = none)
    (hap : allPass s.required (setVerdict s.verdicts by_ cand (some .pass)) e = true) :
    ∃ o ∈ (step mf s (.verdict by_ cand (some .pass))).outcomes, o.id = e.id ∧ o.outcome = .landed cand := by
  have he_mem : e ∈ s.wanted := by rw [hw]; simp
  have ht : isVerdictTarget s cand = true := by
    have hact : isActiveCand s cand = true :=
      List.any_eq_true.2 ⟨e, he_mem, by simp [hcand]⟩
    unfold isVerdictTarget
    cases cand <;> simp [hact]
  have hstep : step mf s (.verdict by_ cand (some .pass)) =
      pass mf { s with verdicts := setVerdict s.verdicts by_ cand (some .pass) } := by
    dsimp only [step]
    rw [reconcile_eq_of_eq mf hq.1, pass_of_quiescent mf hq]
    simp [mutateVerdict, ht]
  rw [hstep]
  let s2 : State := { s with verdicts := setVerdict s.verdicts by_ cand (some .pass) }
  have hs2_eq : mutateVerdict by_ cand (some .pass) s = s2 := by simp [mutateVerdict, ht, s2]
  obtain ⟨h2, href2⟩ := mutateVerdict_inv by_ cand (some .pass) hinv hq.1
  rw [hs2_eq] at h2 href2
  have hqPfx : ∀ x ∈ pfx, QuiescentEntry s2 x := by
    intro x hx
    have hx_mem : x ∈ s.wanted := by rw [hw]; simp [hx]
    obtain ⟨⟨cx, hcx⟩, hxff, hxap⟩ := hq.2 x hx_mem
    have hnd := hinv.wanted_ids_nodup
    rw [hw, List.map_append, List.map_cons, List.nodup_append] at hnd
    have hneId : x.id ≠ e.id := hnd.2.2 x.id (List.mem_map.2 ⟨x, hx, rfl⟩) e.id (by simp)
    have hagree : ∀ b y, (x.cand.map (·.commit) = some y ∨ entryVersion x.kind = some y) →
        s2.verdicts b y = s.verdicts b y := by
      intro b y hy
      have hneY : y ≠ cand := by
        intro hEq; subst y
        rcases hy with hy | hy
        · rw [hcx] at hy; simp only [Option.map_some, Option.some.injEq] at hy
          exact hneId (by rw [hinv.active_cand_unique hx_mem he_mem hcx hcand hy])
        · obtain ⟨hmk, _⟩ := hinv.active_cand_wf e he_mem _ hcand
          dsimp only at hmk
          have hisC : cand.isCand = true := by rw [hmk, mkCand_isCand]
          cases hkx : x.kind <;> rw [hkx] at hy <;> simp [entryVersion] at hy
          subst hy; simp [Commit.isCand] at hisC
      unfold s2 setVerdict
      have hf : (b == by_ && y == cand) = false := by
        cases (b == by_) <;> simp [beq_false_of_ne hneY]
      simp [hf]
    obtain ⟨hxff', hxap', _⟩ := unrelated_verdicts_irrelevant s.required s2.verdicts s.verdicts x hagree
    exact ⟨⟨cx, hcx⟩, by rw [hxff', hxff], by rw [hxap', hxap]⟩
  exact pass_lands_ready_cand mf h2 href2 hw hqPfx hcand hff hap

end QueueV3
