import AigitFormal.QueueV3.Safety

/-!
# QueueV3 helpers for `enqueue` idempotency

Proves:
1. `passFuel_no_revert_new`: a newly landed commit `cNew` is never reverted by pre-existing
   queue entries during the same `pass`.
2. `pass_single_dirty_entry`: classifies the exact outcome of `pass` on a queue that is
   quiescent except for one newly added/replaced entry with `cand = none`.
-/

namespace QueueV3

/-! ## A newly landed commit is never reverted by pre-existing entries in the same `pass` -/

private theorem mem_of_mem_takeWhile {α : Type} {p : α → Bool} :
    ∀ {xs : List α} {x : α}, x ∈ xs.takeWhile p → x ∈ xs
  | [], _, hx => by simp at hx
  | a :: as, x, hx => by
    simp only [List.takeWhile_cons] at hx
    cases hp : p a
    · rw [hp] at hx; simp at hx
    · rw [hp] at hx; simp only [ite_true, List.mem_cons] at hx ⊢
      rcases hx with rfl | hx
      · exact Or.inl rfl
      · exact Or.inr (mem_of_mem_takeWhile hx)

private theorem commitsBetween_depth_le {to up : Commit} :
    ∀ {cs : List Commit}, StrictDepth cs → ∀ x ∈ commitsBetween to up cs,
      commitDepth x ≤ commitDepth up
  | [], _, _, hx => by simp [commitsBetween] at hx
  | a :: as, hsd, x, hx => by
    unfold commitsBetween at hx
    simp only [List.dropWhile_cons] at hx
    cases hne : (a != up)
    · rw [hne] at hx; simp only [Bool.false_eq_true, ite_false] at hx
      have ha : a = up := by
        cases hEq : (a == up)
        · simp [bne, hEq] at hne
        · exact beq_iff_eq.1 hEq
      have hmem : x ∈ a :: as := mem_of_mem_takeWhile hx
      rw [← ha]
      exact strictDepth_le_head (by simp) hsd x hmem
    · rw [hne] at hx; simp only [ite_true] at hx
      exact commitsBetween_depth_le hsd.2 x hx

private theorem passScan_preserves_target_guard (mf : MergeFn) (cNew : Commit) :
    ∀ (rem keptRev : List Entry) (s : State),
      (∀ e ∈ keptRev, (∀ l, e.kind = .revert l → l ≠ cNew) ∧
        (∀ to up, e.kind = .rollback to up → commitDepth up < commitDepth cNew)) →
      (∀ e ∈ rem, (∀ l, e.kind = .revert l → l ≠ cNew) ∧
        (∀ to up, e.kind = .rollback to up → commitDepth up < commitDepth cNew)) →
      match passScan mf s keptRev rem with
      | .done s' => s'.reverted = s.reverted
      | .landed sCr _ =>
        sCr.reverted = s.reverted ∧
        ∀ e ∈ sCr.wanted, (∀ l, e.kind = .revert l → l ≠ cNew) ∧
          (∀ to up, e.kind = .rollback to up → commitDepth up < commitDepth cNew)
  | [], keptRev, s, _, _ => by simp [passScan]
  | e :: rest, keptRev, s, hkept, hrem => by
    have he := hrem e (List.mem_cons_self ..)
    have hrest : ∀ x ∈ rest, (∀ l, x.kind = .revert l → l ≠ cNew) ∧
        (∀ to up, x.kind = .rollback to up → commitDepth up < commitDepth cNew) :=
      fun x hx => hrem x (List.mem_cons_of_mem _ hx)
    dsimp only [passScan]
    cases he1 : ensureCand mf s e with
    | ended ended v1 =>
      dsimp only
      exact passScan_preserves_target_guard mf cNew rest keptRev _ hkept hrest
    | ready e1 v1 =>
      dsimp only
      have hk1 : e1.kind = e.kind := by
        unfold ensureCand at he1
        cases hec : e.cand with
        | none =>
          rw [hec] at he1; unfold buildNewCand at he1; dsimp only at he1
          split at he1
          · cases he1
          · cases hm : mf (dbMain s) e.kind <;> rw [hm] at he1 <;> simp at he1
            rw [← he1.1]
        | some ec =>
          rw [hec] at he1; dsimp only at he1
          cases hbase : (ec.base == dbMain s)
          · rw [hbase] at he1; simp only [Bool.false_eq_true, ite_false] at he1
            unfold buildNewCand at he1; dsimp only at he1
            split at he1
            · cases he1
            · cases hm : mf (dbMain s) e.kind <;> rw [hm] at he1 <;> simp at he1
              rw [← he1.1]
          · rw [hbase] at he1; simp only [ite_true, Step1Res.ready.injEq] at he1
            rw [← he1.1]
      have he1g : (∀ l, e1.kind = .revert l → l ≠ cNew) ∧
          (∀ to up, e1.kind = .rollback to up → commitDepth up < commitDepth cNew) := by
        rw [hk1]; exact he
      cases firstFail s.required v1 e1 with
      | some by_ =>
        dsimp only
        exact passScan_preserves_target_guard mf cNew rest keptRev _ hkept hrest
      | none =>
        dsimp only
        cases allPass s.required v1 e1
        · simp only [Bool.false_eq_true, ite_false]
          exact passScan_preserves_target_guard mf cNew rest (e1 :: keptRev) _
            (fun x hx => by
              simp only [List.mem_cons] at hx
              rcases hx with rfl | hx
              · exact he1g
              · exact hkept x hx) hrest
        · simp only [↓reduceIte]
          cases e1.cand with
          | none =>
            dsimp only
            exact passScan_preserves_target_guard mf cNew rest (e1 :: keptRev) _
              (fun x hx => by
                simp only [List.mem_cons] at hx
                rcases hx with rfl | hx
                · exact he1g
                · exact hkept x hx) hrest
          | some ec =>
            dsimp only
            refine ⟨rfl, fun x hx => ?_⟩
            simp only [List.mem_append, List.mem_cons, List.mem_reverse] at hx
            rcases hx with hx | rfl | hx
            · exact hkept x hx
            · exact he1g
            · exact hrest x hx

theorem passFuel_no_revert_new (mf : MergeFn) (cNew : Commit) :
    ∀ (fuel : Nat) (s : State),
      Inv s → s.refChain = s.dbChain → s.wanted.length < fuel →
      cNew ∉ s.reverted →
      (∀ e ∈ s.wanted, (∀ l, e.kind = .revert l → l ≠ cNew) ∧
        (∀ to up, e.kind = .rollback to up → commitDepth up < commitDepth cNew)) →
      cNew ∉ (passFuel mf fuel s).reverted
  | 0, _, _, _, hlt, _, _ => by omega
  | fuel + 1, s, hinv, href, hlt, hnr, hguard => by
    have hsc : ScanInv s [] s.wanted := ⟨hinv, href, by simp⟩
    have hscan := passScan_inv mf s.wanted [] s hsc
    have hpg := passScan_preserves_target_guard mf cNew s.wanted [] s (by simp) hguard
    dsimp only [passFuel]
    cases hres : passScan mf s [] s.wanted with
    | done s' =>
      rw [hres] at hpg; rw [hpg]; exact hnr
    | landed sCr cand =>
      rw [hres] at hscan hpg
      obtain ⟨hcr_inv, hcr_ref, hisC, _, _, _, _, _, hlen⟩ := hscan
      obtain ⟨hrevCr, hgCr⟩ := hpg
      obtain ⟨hinv', href'⟩ := hcr_inv.applyCommitToDb_cons hcr_ref
      have hlen' := applyCommitToDb_wanted_lt hcr_inv hcr_ref hisC
      simp at hlen
      obtain ⟨_, hcand_or⟩ := hcr_inv.ref_pending_valid cand hcr_ref
      rcases hcand_or with hfalse | ⟨e, he_mem, htr, _⟩
      · rw [hisC] at hfalse; cases hfalse
      · have heg := hgCr e he_mem
        have hnr' : cNew ∉ (applyCommitToDb sCr cand).reverted := by
          simp only [applyCommitToDb, htr]
          cases hk : e.kind with
          | land _ _ => rw [hrevCr]; exact hnr
          | revert l =>
            intro hm
            rcases appendUnique_mem.1 hm with hm | rfl
            · exact hnr (hrevCr ▸ hm)
            · exact heg.1 cNew hk rfl
          | rollback to up =>
            intro hm
            rcases appendUniqueAll_mem.1 hm with hm | hm
            · exact hnr (hrevCr ▸ hm)
            · obtain ⟨l, hl, hlc⟩ := List.mem_map.1 hm
              have hseg : l.commit ∈ commitsBetween to up sCr.dbChain :=
                List.contains_iff_mem.1 (List.mem_filter.1 hl).2
              have hle := commitsBetween_depth_le hcr_inv.db_strict_depth l.commit hseg
              have hlt' := heg.2 to up hk
              rw [hlc] at hle; omega
        have hguard' : ∀ x ∈ (applyCommitToDb sCr cand).wanted,
            (∀ l, x.kind = .revert l → l ≠ cNew) ∧
            (∀ to up, x.kind = .rollback to up → commitDepth up < commitDepth cNew) := by
          intro x hx
          obtain ⟨pfx, sfx, hw⟩ := List.append_of_mem he_mem
          have hpfx : ∀ y ∈ pfx, y.kind ≠ e.kind := by
            intro y hy hyk
            have hy_mem : y ∈ sCr.wanted := by rw [hw]; simp [hy]
            have hid := hcr_inv.unique_active_kind y hy_mem e he_mem hyk
            have hnd := hcr_inv.wanted_ids_nodup
            rw [hw, List.map_append, List.map_cons, List.nodup_append] at hnd
            exact hnd.2.2 y.id (List.mem_map.2 ⟨y, hy, rfl⟩) e.id (by simp) hid
          have hpop : popEntryByKind e.kind sCr.wanted = (some e, pfx ++ sfx) := by
            rw [hw]; exact popEntryByKind_of_unique rfl hpfx
          have hw' : (applyCommitToDb sCr cand).wanted = pfx ++ sfx := by
            simp [applyCommitToDb, htr, hpop]
          rw [hw'] at hx
          have hxOld : x ∈ sCr.wanted := by
            rw [hw]; simp only [List.mem_append, List.mem_cons] at hx ⊢
            rcases hx with hx | hx <;> simp [hx]
          exact hgCr x hxOld
        exact passFuel_no_revert_new mf cNew fuel _ hinv' href' (by omega) hnr' hguard'

/-! ## Scanning a queue that is quiescent except for one dirty entry `e` with `e.cand = none` -/

theorem passScan_prefix_quiescent (mf : MergeFn) :
    ∀ (pfx sfx : List Entry) (keptRev : List Entry) (s : State),
      (∀ x ∈ pfx, QuiescentEntry s x) →
      passScan mf s keptRev (pfx ++ sfx) = passScan mf s (pfx.reverse ++ keptRev) sfx
  | [], _, keptRev, s, _ => by simp
  | x :: xs, sfx, keptRev, s, hq => by
    obtain ⟨⟨cx, hcx⟩, hff, hap⟩ := hq x (List.mem_cons_self ..)
    have hens : ensureCand mf s x = .ready x s.verdicts := by simp [ensureCand, hcx]
    simp only [List.cons_append, passScan, hens, hff, hap, Bool.false_eq_true, ite_false]
    rw [passScan_prefix_quiescent mf xs sfx (x :: keptRev) s (fun y hy => hq y (List.mem_cons_of_mem _ hy))]
    simp [List.reverse_cons, List.append_assoc]

theorem passScan_tail_quiescent (mf : MergeFn) :
    ∀ (sfx keptRev : List Entry) (s : State),
      (∀ x ∈ sfx, QuiescentEntry s x) →
      passScan mf s keptRev sfx = .done { s with wanted := keptRev.reverse ++ sfx }
  | [], keptRev, s, _ => by simp [passScan]
  | x :: xs, keptRev, s, hq => by
    obtain ⟨⟨cx, hcx⟩, hff, hap⟩ := hq x (List.mem_cons_self ..)
    have hens : ensureCand mf s x = .ready x s.verdicts := by simp [ensureCand, hcx]
    simp only [passScan, hens, hff, hap, Bool.false_eq_true, ite_false]
    rw [passScan_tail_quiescent mf xs (x :: keptRev) s (fun y hy => hq y (List.mem_cons_of_mem _ hy))]
    simp [List.reverse_cons, List.append_assoc]

/-- Outcome of running `pass mf s2` when `s2` is quiescent except for a single entry `e` with
`e.cand = none` and a fresh candidate (no verdicts on `mkCand (dbMain s2) e.id e.kind`). -/
theorem pass_single_dirty_entry (mf : MergeFn) {s2 : State} (hinv : Inv s2)
    (href : s2.refChain = s2.dbChain) {pfx sfx : List Entry} {e : Entry}
    (hw : s2.wanted = pfx ++ e :: sfx) (hec : e.cand = none)
    (hqPfx : ∀ x ∈ pfx, QuiescentEntry s2 x)
    (hqSfx : ∀ x ∈ sfx, QuiescentEntry s2 x)
    (hfresh : ∀ by_, s2.verdicts by_ (mkCand (dbMain s2) e.id e.kind) = none) :
    let s' := pass mf s2
    (∃ e1 ∈ s'.wanted, e1.kind = e.kind) ∨
    (s'.dbChain = s2.dbChain ∧ s'.wanted = pfx ++ sfx ∧ hasMatchingEnded s' e.kind = true) ∨
    (let cand := mkCand (dbMain s2) e.id e.kind
     let e1 := { e with cand := some { commit := cand, base := dbMain s2 } }
     let sCr := { s2 with refChain := cand :: s2.refChain, wanted := pfx ++ e1 :: sfx }
     s' = pass mf (applyCommitToDb sCr cand)) := by
  intro s'
  have hpfx_scan : passScan mf s2 [] s2.wanted = passScan mf s2 pfx.reverse (e :: sfx) := by
    rw [hw]
    simpa using passScan_prefix_quiescent mf pfx (e :: sfx) [] s2 hqPfx
  unfold s' pass
  dsimp only [passFuel]
  rw [hpfx_scan]
  dsimp only [passScan]
  have hens_eq : ensureCand mf s2 e = buildNewCand mf s2 e s2.verdicts := by
    simp [ensureCand, hec]
  rw [hens_eq]
  unfold buildNewCand
  dsimp only
  have hend_imm : ∀ (out : Outcome), (out = .noop ∨ out = .rejected .conflict) →
      let en : EndedEntry :=
        { id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt
          mainAt := dbMain s2, cand := none, outcome := out }
      let sEnd := { s2 with outcomes := s2.outcomes ++ [en] }
      let sRes := match passScan mf sEnd pfx.reverse sfx with
        | .done s0 => s0
        | .landed sCr cand => passFuel mf s2.wanted.length (applyCommitToDb sCr cand)
      sRes.dbChain = s2.dbChain ∧ sRes.wanted = pfx ++ sfx ∧ hasMatchingEnded sRes e.kind = true := by
    intro out hout en sEnd sRes
    have hqSfx' : ∀ x ∈ sfx, QuiescentEntry sEnd x := hqSfx
    have ht := passScan_tail_quiescent mf sfx pfx.reverse sEnd hqSfx'
    have hsRes : sRes = { sEnd with wanted := pfx ++ sfx } := by
      simp only [sRes, ht, List.reverse_reverse]
    rw [hsRes]
    refine ⟨rfl, rfl, ?_⟩
    apply List.any_eq_true.2
    refine ⟨en, by simp [sEnd], ?_⟩
    rcases hout with rfl | rfl <;> simp [en, sEnd, dbMain]
  cases hrev : isAlreadyReverted s2 e.kind
  · simp only [Bool.false_eq_true, ite_false]
    cases hmf : mf (dbMain s2) e.kind with
    | conflict =>
      exact Or.inr (Or.inl (hend_imm (.rejected .conflict) (Or.inr rfl)))
    | noop =>
      exact Or.inr (Or.inl (hend_imm .noop (Or.inl rfl)))
    | ok =>
      dsimp only
      let cand := mkCand (dbMain s2) e.id e.kind
      let e1 : Entry := { e with cand := some { commit := cand, base := dbMain s2 } }
      cases hff : firstFail s2.required s2.verdicts e1 with
      | some byF =>
        dsimp only
        have hvfail : hasVersionFail s2.required s2.verdicts e.kind = true := by
          unfold firstFail at hff
          have hmem : byF ∈ s2.required := List.mem_of_find?_eq_some hff
          have hfind := List.find?_some hff
          have heff : entryEffVerdict s2.verdicts byF e1 = some .fail := beq_iff_eq.1 hfind
          unfold entryEffVerdict effVerdict at heff
          simp only [e1, cand, Option.map_some, Option.bind_some, hfresh byF] at heff
          cases hva : entryVersion e.kind with
          | none => rw [hva] at heff; simp at heff
          | some vc =>
            rw [hva] at heff; simp only [Option.bind_some] at heff
            unfold hasVersionFail; rw [hva]
            apply List.any_eq_true.2
            refine ⟨byF, hmem, ?_⟩
            cases hvv : s2.verdicts byF vc with
            | none => simp [hvv] at heff
            | some d => cases d <;> simp [hvv] at heff ⊢
        have hvdel_eq : delCommitVerdicts s2.verdicts cand = s2.verdicts := by
          funext b x
          by_cases hx : x = cand
          · subst hx; simp [delCommitVerdicts]; exact (hfresh b).symm
          · exact delCommitVerdicts_ne _ _ _ _ hx
        let en : EndedEntry :=
          { id := e1.id, kind := e1.kind, enqueuedAt := e1.enqueuedAt
            mainAt := dbMain s2, cand := e1.cand, outcome := .rejected (.hook byF) }
        have hdel_opt : delOptCandVerdicts s2.verdicts (Option.map (fun x => x.commit) e1.cand) = s2.verdicts := by
          simp [e1, delOptCandVerdicts, hvdel_eq]
        let sEnd : State := { s2 with verdicts := s2.verdicts, outcomes := s2.outcomes ++ [en] }
        let sHook : State :=
          { s2 with
            verdicts := delOptCandVerdicts s2.verdicts (Option.map (fun x => x.commit) e1.cand)
            outcomes := s2.outcomes ++ [en] }
        have hqSfx' : ∀ x ∈ sfx, QuiescentEntry sEnd x := hqSfx
        have ht := passScan_tail_quiescent mf sfx pfx.reverse sEnd hqSfx'
        right; left
        have hsHook_eq : sHook = sEnd := by simp [sHook, sEnd, hdel_opt]
        have hres_eq : (match passScan mf sHook pfx.reverse sfx with
          | .done s0 => s0
          | .landed sCr c => passFuel mf s2.wanted.length (applyCommitToDb sCr c)) =
          { sEnd with wanted := pfx ++ sfx } := by
          rw [hsHook_eq, ht]; simp
        change (let sR := match passScan mf sHook pfx.reverse sfx with
          | .done s0 => s0
          | .landed sCr c => passFuel mf s2.wanted.length (applyCommitToDb sCr c)
          sR.dbChain = s2.dbChain ∧ sR.wanted = pfx ++ sfx ∧ hasMatchingEnded sR e.kind = true)
        dsimp only
        rw [hres_eq]
        refine ⟨rfl, rfl, ?_⟩
        apply List.any_eq_true.2
        exact ⟨en, by simp [sEnd], by simp [en, sEnd, dbMain, e1, hvfail]⟩
      | none =>
        dsimp only
        cases hap : allPass s2.required s2.verdicts e1
        · simp only [Bool.false_eq_true, ite_false]
          have ht := passScan_tail_quiescent mf sfx (e1 :: pfx.reverse) s2 hqSfx
          rw [ht]
          left
          refine ⟨e1, ?_, rfl⟩
          simp [List.reverse_cons]
        · simp only [↓reduceIte]
          right; right
          let sCr : State := { s2 with refChain := cand :: s2.refChain, wanted := pfx ++ e1 :: sfx }
          have hsc : ScanInv s2 [] s2.wanted := ⟨hinv, href, by simp⟩
          have hscan := passScan_inv mf s2.wanted [] s2 hsc
          have hland_eq : passScan mf s2 [] s2.wanted = .landed sCr cand := by
            rw [hpfx_scan]; dsimp only [passScan]
            rw [hens_eq]; unfold buildNewCand; dsimp only
            rw [hrev]; simp only [Bool.false_eq_true, ite_false]
            rw [hmf]; dsimp only
            rw [hff]; dsimp only
            rw [hap]; simp [sCr, e1, cand]
          rw [hland_eq] at hscan
          obtain ⟨hcr_inv, hcr_ref, hisC, _, _, _, _, _, hlen⟩ := hscan
          obtain ⟨hinv', href'⟩ := hcr_inv.applyCommitToDb_cons hcr_ref
          have hlen' := applyCommitToDb_wanted_lt hcr_inv hcr_ref hisC
          simp at hlen
          have hgoal_eq : passFuel mf s2.wanted.length (applyCommitToDb sCr cand) =
              pass mf (applyCommitToDb sCr cand) :=
            passFuel_eq_of_gt mf s2.wanted.length ((applyCommitToDb sCr cand).wanted.length + 1)
              (applyCommitToDb sCr cand) hinv' href' (by omega) (Nat.lt_succ_self _)
          rw [List.reverse_reverse]
          exact hgoal_eq
  · simp only [↓reduceIte]
    exact Or.inr (Or.inl (hend_imm .noop (Or.inl rfl)))

end QueueV3
