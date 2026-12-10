import AigitFormal.Multi.ConvergeFullAux

/-!
# Multi-machine protocol: Re-enqueue Settling & Fast-Forward Step Lemmas (`ConvergeFullStep.lean`)

Supports `ConvergeFull.lean` (F-18 full-round convergence including `syncReenqueueReverted`):
* `ReenqueueSettledAt`, `doSyncReenqueueReverted_noop_of_settled`, `landOnlyExt_preserves_settled`
* `doSyncReenqueueReverted_settles`: running `doSyncReenqueueReverted` from `m.main = sh` settles
  `m` via a `LandOnlyExt`.
* `trunkSyncRound_fast_forward_ext` & `trunkSyncRound_push_landOnly`: pushing and fast-forwarding
  a `LandOnlyExt` without introducing any revert or conflict.
* `trunkMicroAct_preserves_landedReconciled`: every `TrunkMicroAct` preserves `LandedReconciled`.
-/

namespace Multi

/-- Extract witness facts from membership in `pendingSyncReverts false true true`. -/
theorem mem_pendingSyncReverts_props {d : Dag} {sh tip : CommitId} {m : MachineId}
    {r targetL ver entryC : CommitId}
    (hmem : (r, targetL, ver, entryC) ∈ pendingSyncReverts false true true d (some sh) tip m) :
    r ∈ reachSet d tip ∧
    (∃ ch, commitLanding d targetL = some (ch, ver)) ∧
    isAncestor d r sh = true ∧
    entryCommitOnFirstParent d tip r = some entryC := by
  have hiff := (mem_pendingSyncReverts_iff.mp hmem).2
  rw [List.mem_flatMap] at hiff
  rcases hiff with ⟨r0, hr0, hbody⟩
  cases hsr : commitSyncRevertTargets d r0 with
  | none => rw [hsr] at hbody; cases hbody
  | some p =>
    rcases p with ⟨targets, creator⟩
    rw [hsr] at hbody; dsimp only at hbody
    split at hbody
    · cases hbody
    · rw [List.mem_filterMap] at hbody
      rcases hbody with ⟨t0, _, hres⟩
      cases hcl : commitLanding d t0 with
      | none => rw [hcl] at hres; cases hres
      | some lv =>
        rcases lv with ⟨ch, v0⟩
        rw [hcl] at hres; dsimp only at hres
        cases hanc : isAncestor d r0 sh with
        | false => rw [hanc] at hres; cases hres
        | true =>
          simp only [hanc, ↓reduceIte] at hres
          cases hec : entryCommitOnFirstParent d tip r0 with
          | none => rw [hec] at hres; cases hres
          | some ec0 =>
            rw [hec] at hres; injection hres with heq
            injection heq with h1 h2; injection h2 with h3 h4; injection h4 with h5 h6
            subst h1; subst h3; subst h5; subst h6
            exact ⟨hr0, ⟨ch, hcl⟩, hanc, hec⟩

theorem trunkInv_commitLanding_verLt {s : State} (ht : TrunkInv s) {c : CommitId}
    {ch : ChangeId} {ver : CommitId} (hcl : commitLanding s.dag c = some (ch, ver)) :
    ver < s.dag.length := by
  unfold commitLanding at hcl
  cases h0 : s.dag[c]? with
  | none => rw [h0] at hcl; cases hcl
  | some n =>
    rw [h0] at hcl; dsimp only at hcl
    cases hk : n.kind with
    | land ch' v' cr =>
      rw [hk] at hcl; injection hcl with h1; injection h1 with _ hv; rcases hv.symm with rfl
      exact ht.knownVerLt cr ver (ht.landCreatorKnown c ch' ver cr ⟨n, h0, hk⟩)
    | git m tag f =>
      cases f with
      | none => rw [hk] at hcl; cases hcl
      | some f0 => exact absurd hk (ht.noForged c n h0 m tag f0)
    | _ => rw [hk] at hcl; cases hcl

/-- Machine `m` has no remaining eligible re-enqueue work at `sh`. -/
def ReenqueueSettledAt (s : State) (m : MachineId) (sh : CommitId) : Prop :=
  ∀ r targetL ver entryC,
    (r, targetL, ver, entryC) ∈ pendingSyncReverts false true true s.dag (some sh) sh m →
    ItemSettledAt s m sh targetL ver entryC

theorem doSyncReenqueueReverted_noop_of_settled {s : State} {m : MachineId} {sh : CommitId}
    (hmain : (s.machines m).main = sh) (hls : (s.machines m).sync.lastShared = some sh)
    (hset : ReenqueueSettledAt s m sh) :
    doSyncReenqueueReverted {} s m = s := by
  unfold doSyncReenqueueReverted; dsimp only; split
  · rfl
  · rw [hls, hmain]
    have hfold : ∀ rs : List (CommitId × CommitId × CommitId × CommitId),
        (∀ it ∈ rs, it ∈ pendingSyncReverts false true true s.dag (some sh) sh m) →
        rs.foldl (fun acc (_, targetL, ver, entryC) =>
          let mcur := acc.machines m
          let alreadyLive := match commitLanding acc.dag targetL with
            | some (ch, _) => liveVersion false acc.dag mcur.main ch ver
            | none => false
          let alreadyAsked := mcur.reqLog.any (fun r => r.ver == ver && isAncestor acc.dag entryC r.mainAt)
          if alreadyLive || alreadyAsked then acc else kernelLandVersion {} acc m ver) s = s := by
      intro rs; induction rs with
      | nil => intro _; rfl
      | cons it rest ih =>
        intro hrs; simp only [List.foldl_cons]
        rcases it with ⟨r, targetL, ver, entryC⟩
        have hstepId : (if ((match commitLanding s.dag targetL with
              | some (ch, _) => liveVersion false s.dag (s.machines m).main ch ver
              | none => false) || (s.machines m).reqLog.any (fun r0 => r0.ver == ver && isAncestor s.dag entryC r0.mainAt)) = true
            then s else kernelLandVersion {} s m ver) = s := by
          by_cases hcond : ((match commitLanding s.dag targetL with
              | some (ch, _) => liveVersion false s.dag (s.machines m).main ch ver
              | none => false) || (s.machines m).reqLog.any (fun r0 => r0.ver == ver && isAncestor s.dag entryC r0.mainAt)) = true
          · simp only [hcond, ↓reduceIte]
          · simp only [Bool.eq_false_iff.mpr hcond, Bool.false_eq_true, ↓reduceIte]
            rcases hset r targetL ver entryC (hrs _ (List.Mem.head _)) with hlv | hask | hnotKv | hguard
            · exfalso; apply hcond; rw [Bool.or_eq_true]; left; rw [hmain]; exact hlv
            · exfalso; apply hcond; rw [Bool.or_eq_true]; right; exact hask
            · unfold kernelLandVersion; dsimp only; rw [hnotKv]; rfl
            · unfold kernelLandVersion; dsimp only
              by_cases hkv : (s.machines m).knownVersions.contains ver = true
              · simp only [hkv, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
                cases hvi : commitVersionInfo s.dag ver with
                | none => rfl
                | some info =>
                  rcases info with ⟨ch, vs, _, _⟩
                  rw [hvi] at hguard; dsimp only at hguard ⊢
                  cases hfc : findChange (s.machines m).changes ch with
                  | none => rfl
                  | some e =>
                    rw [hfc] at hguard; dsimp only at hguard ⊢
                    by_cases hlv0 : liveVersion false s.dag (s.machines m).main ch ver = true
                    · simp only [hlv0, ↓reduceIte]
                    · simp only [Bool.eq_false_iff.mpr hlv0, Bool.false_eq_true, ↓reduceIte]
                      rcases hguard with hlvG | hcl | hnew
                      · rw [hmain] at hlv0; exact absurd hlvG hlv0
                      · simp only [hcl, ↓reduceIte]
                      · by_cases hecl : e.closed.isSome = true
                        · simp only [hecl, ↓reduceIte]
                        · simp only [Bool.eq_false_iff.mpr hecl, Bool.false_eq_true, ↓reduceIte]
                          rw [hmain]; simp; intro hcontra; exfalso
                          rw [List.any_eq_true] at hnew; rcases hnew with ⟨x, hx, hxc⟩
                          rw [Bool.and_eq_true, Bool.and_eq_true, beq_iff_eq] at hxc
                          have h0 := hcontra x hx hxc.1.1 hxc.1.2
                          cases hxv : commitVersionInfo s.dag x.ver with
                          | none => rw [hxv] at hxc; cases hxc.2
                          | some p => rw [hxv] at hxc h0; exact Bool.noConfusion (hxc.2.symm.trans h0)
              · simp only [Bool.eq_false_iff.mpr hkv, Bool.not_false, ↓reduceIte]
        rw [hstepId]; exact ih (fun x hx => hrs x (List.Mem.tail _ hx))
    exact hfold _ (fun _ h => h)

theorem landOnlyExt_preserves_settled {s s' : State}
    (ht : TrunkInv s) (ht' : TrunkInv s') {m : MachineId} {sh sh' : CommitId}
    (hshLt : sh < s.dag.length) (hext : LandOnlyExt s.dag s'.dag sh sh')
    (hkv : (s'.machines m).knownVersions = (s.machines m).knownVersions)
    (hreq : ∀ r ∈ (s.machines m).reqLog, r ∈ (s'.machines m).reqLog)
    (hchClosed : ∀ ch e, findChange (s.machines m).changes ch = some e →
      ∃ e', findChange (s'.machines m).changes ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true))
    (hchNone : ∀ ch, findChange (s.machines m).changes ch = none → findChange (s'.machines m).changes ch = none)
    (hset : ReenqueueSettledAt s m sh) :
    ReenqueueSettledAt s' m sh' := by
  intro r targetL ver entryC hmem'
  have hmem := (landOnlyExt_pendingSyncReverts_mem ht.dagWf ht'.dagWf ht.revertTargets hshLt hext m).mp hmem'
  have ⟨_, ⟨ch, hcl⟩, _, _⟩ := mem_pendingSyncReverts_props hmem
  have htlLt : targetL < s.dag.length := by
    unfold commitLanding at hcl; cases h0 : s.dag[targetL]? with
    | none => rw [h0] at hcl; cases hcl
    | some _ => exact (List.getElem?_eq_some_iff.mp h0).1
  exact itemSettledAt_transport ht ht' hshLt htlLt (trunkInv_commitLanding_verLt ht hcl) hext
    hkv hreq hchClosed hchNone (hset r targetL ver entryC hmem)

theorem doSyncReenqueueReverted_settles {s : State} (ht : TrunkInv s) {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh) (hm : machineReady s m)
    (hmain : (s.machines m).main = sh) (hls : (s.machines m).sync.lastShared = some sh)
    (hrec : LandedReconciled s m) :
    let s1 := doSyncReenqueueReverted {} s m
    TrunkInv s1 ∧ LandOnlyExt s.dag s1.dag sh (s1.machines m).main ∧
    s1.remote = s.remote ∧ (∀ m', m' ≠ m → s1.machines m' = s.machines m') ∧
    (∀ m', machineReady s m' → machineReady s1 m') ∧
    LandedReconciled s1 m ∧ ReenqueueSettledAt s1 m (s1.machines m).main := by
  have hnf := hm.2.1; have hnd := hm.2.2.1
  let revs := pendingSyncReverts false true true s.dag (some sh) sh m
  let stepFn : State → CommitId × CommitId × CommitId × CommitId → State := fun acc (_, targetL, ver, entryC) =>
    let mcur := acc.machines m
    let alreadyLive := match commitLanding acc.dag targetL with
      | some (ch, _) => liveVersion false acc.dag mcur.main ch ver
      | none => false
    let alreadyAsked := mcur.reqLog.any (fun r => r.ver == ver && isAncestor acc.dag entryC r.mainAt)
    if alreadyLive || alreadyAsked then acc else kernelLandVersion {} acc m ver
  have hs1Eq : doSyncReenqueueReverted {} s m = revs.foldl stepFn s := by
    unfold doSyncReenqueueReverted
    simp only [hnf, hnd, hls, hmain, Bool.or_false, Bool.false_eq_true, ↓reduceIte]
    rfl
  have hstepOne : ∀ (acc : State) (it : CommitId × CommitId × CommitId × CommitId),
      TrunkInv acc → LandedReconciled acc m →
      let acc' := stepFn acc it
      TrunkInv acc' ∧ LandOnlyExt acc.dag acc'.dag (acc.machines m).main (acc'.machines m).main ∧
      acc'.remote = acc.remote ∧ (∀ m', m' ≠ m → acc'.machines m' = acc.machines m') ∧
      (acc'.machines m).online = (acc.machines m).online ∧ (acc'.machines m).forgotten = (acc.machines m).forgotten ∧
      (acc'.machines m).dupMachine = (acc.machines m).dupMachine ∧ (acc'.machines m).site = (acc.machines m).site ∧
      (acc'.machines m).knownVersions = (acc.machines m).knownVersions ∧
      (∀ r ∈ (acc.machines m).reqLog, r ∈ (acc'.machines m).reqLog) ∧
      LandedReconciled acc' m ∧
      (∀ ch e, findChange (acc.machines m).changes ch = some e →
        ∃ e', findChange (acc'.machines m).changes ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true)) ∧
      (∀ ch, findChange (acc.machines m).changes ch = none → findChange (acc'.machines m).changes ch = none) := by
    intro acc it hacc hrecA; rcases it with ⟨r, targetL, ver, entryC⟩
    dsimp only [stepFn]; split
    · exact ⟨hacc, landOnlyExt_refl _ _, rfl, fun _ _ => rfl, rfl, rfl, rfl, rfl, rfl, fun _ h => h, hrecA,
        fun _ e h => ⟨e, h, id⟩, fun _ h => h⟩
    · have hkl := kernelLandVersion_landOnlyExt hacc.toFullBasicInv m ver
      have ht' : TrunkInv (kernelLandVersion {} acc m ver) := step_trunkInv hacc (a := .localLand m ver) rfl
      have hrecCh : LandedReconciled (kernelLandVersion {} acc m ver) m ∧
          (∀ ch e, findChange (acc.machines m).changes ch = some e →
            ∃ e', findChange ((kernelLandVersion {} acc m ver).machines m).changes ch = some e' ∧
              (e.closed.isSome = true → e'.closed.isSome = true)) ∧
          (∀ ch, findChange (acc.machines m).changes ch = none →
            findChange ((kernelLandVersion {} acc m ver).machines m).changes ch = none) := by
        have htriv : LandedReconciled acc m ∧ (∀ ch e, findChange (acc.machines m).changes ch = some e →
            ∃ e', findChange (acc.machines m).changes ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true)) ∧
            (∀ ch, findChange (acc.machines m).changes ch = none → findChange (acc.machines m).changes ch = none) :=
          ⟨hrecA, fun _ e h => ⟨e, h, id⟩, fun _ h => h⟩
        unfold kernelLandVersion; dsimp only
        split
        · exact htriv
        · split
          · exact htriv
          · rename_i ch _ _ _ _; split
            · exact htriv
            · split
              · exact htriv
              · split
                · exact htriv
                · split
                  · exact htriv
                  · split
                    · exact htriv
                    · split
                      · exact ⟨fun e he hcl => by simp only [updMachine_same] at he ⊢; exact hrecA e he hcl,
                          fun _ e h => ⟨e, by simpa [updMachine_same] using h, id⟩, fun _ h => by simpa [updMachine_same] using h⟩
                      · rename_i mergedTree _
                        split
                        · exact ⟨fun e he hcl => by simp only [updMachine_same] at he ⊢; exact hrecA e he hcl,
                            fun _ e h => ⟨e, by simpa [updMachine_same] using h, id⟩, fun _ h => by simpa [updMachine_same] using h⟩
                        · let node : CommitNode := { parents := [(acc.machines m).main], kind := .land ch ver m, tree := mergedTree }
                          let d' := (internCommit acc.dag node).1
                          let lid := (internCommit acc.dag node).2
                          have hp := internCommit_prefix acc.dag node
                          have hwf' : DagWf d' := internCommit_wf hacc.dagWf (fun p hp0 => by
                            simp only [node, List.mem_singleton] at hp0; subst hp0; exact hacc.mainLt m)
                          have hpar : parentsOf d' lid = [(acc.machines m).main] := by unfold parentsOf; rw [internCommit_node acc.dag node]
                          have hext : LandOnlyExt acc.dag d' (acc.machines m).main lid :=
                            ⟨hp, isAncestor_step hwf' (by rw [hpar]; exact List.Mem.head _) (isAncestor_refl _ _), fun c hcL hcNotM => by
                              rcases isAncestor_cases hwf' hcL with rfl | ⟨q, hq, hcq⟩
                              · exact ⟨by rw [hpar]; rfl, by unfold commitRevertTargets; rw [internCommit_node acc.dag node],
                                  by unfold commitSyncRevertTargets; rw [internCommit_node acc.dag node]⟩
                              · rw [hpar, List.mem_singleton] at hq; subst hq; rw [hcq] at hcNotM; cases hcNotM⟩
                          have hrc := reconcileChangesOnMain_preserves_closed_of_reconciled hacc.dagWf hwf' hacc.revertTargets
                            (hacc.mainLt m) hext hrecA
                          exact ⟨fun e he hcl => by
                              simp only [updMachine_same] at he ⊢
                              exact reconcileChangesOnMain_landedReconciled d'
                                { acc.machines m with main := lid, reqLog := (acc.machines m).reqLog ++ [{ ver := ver, mainAt := (acc.machines m).main, outcome := .landed lid }] } e he hcl,
                            fun ch0 e0 h0 => by simp only [updMachine_same]; exact hrc.1 ch0 e0 h0,
                            fun ch0 h0 => by simp only [updMachine_same]; exact hrc.2 ch0 h0⟩
      exact ⟨ht', hkl.1, hkl.2.1, hkl.2.2.1, hkl.2.2.2.1, hkl.2.2.2.2.1, hkl.2.2.2.2.2.1, hkl.2.2.2.2.2.2.1,
        hkl.2.2.2.2.2.2.2.2.1, hkl.2.2.2.2.2.2.2.2.2, hrecCh.1, hrecCh.2.1, hrecCh.2.2⟩
  have hsettledItem : ∀ (acc : State) (r targetL ver entryC : CommitId),
      TrunkInv acc → (r, targetL, ver, entryC) ∈ revs → LandOnlyExt s.dag acc.dag sh (acc.machines m).main →
      ItemSettledAt (stepFn acc (r, targetL, ver, entryC)) m ((stepFn acc (r, targetL, ver, entryC)).machines m).main targetL ver entryC := by
    intro acc r targetL ver entryC hacc hmem hext
    have ⟨_, ⟨chCl, hcl⟩, _, hentry⟩ := mem_pendingSyncReverts_props hmem
    have hentryAcc : isAncestor acc.dag entryC (acc.machines m).main = true :=
      isAncestor_trans hacc.dagWf (isAncestor_mono_prefix ht.dagWf hext.1
        (firstParentChain_mem_isAncestor ht.dagWf (List.mem_of_find?_eq_some hentry))) hext.2.1
    dsimp only [stepFn]
    by_cases hskip : ((match commitLanding acc.dag targetL with
        | some (ch, _) => liveVersion false acc.dag (acc.machines m).main ch ver
        | none => false) || (acc.machines m).reqLog.any (fun r0 => r0.ver == ver && isAncestor acc.dag entryC r0.mainAt)) = true
    · simp only [hskip, ↓reduceIte]; rw [Bool.or_eq_true] at hskip
      rcases hskip with h1 | h2; exact Or.inl h1; exact Or.inr (Or.inl h2)
    · simp only [Bool.eq_false_iff.mpr hskip, Bool.false_eq_true, ↓reduceIte]
      cases hkv : (acc.machines m).knownVersions.contains ver with
      | false => right; right; left; rw [kernelLandVersion_knownVersions_eq]; exact hkv
      | true =>
        cases hvi : commitVersionInfo acc.dag ver with
        | none =>
          have hnoop : kernelLandVersion {} acc m ver = acc := by unfold kernelLandVersion; simp [hvi]
          right; right; right; rw [hnoop, hvi]; trivial
        | some info =>
          rcases info with ⟨ch, vs, ow, base⟩
          cases hfc : findChange (acc.machines m).changes ch with
          | none =>
            have hnoop : kernelLandVersion {} acc m ver = acc := by unfold kernelLandVersion; simp [hvi, hfc]
            right; right; right; rw [hnoop, hvi]; dsimp only; rw [hfc]; trivial
          | some e =>
            cases hecl : e.closed with
            | some _ =>
              have hnoop : kernelLandVersion {} acc m ver = acc := by
                unfold kernelLandVersion; dsimp only
                simp only [hkv, hvi, hfc, hecl, Option.isSome_some, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
                split <;> rfl
              right; right; right; rw [hnoop, hvi]; dsimp only; rw [hfc]; dsimp only
              exact Or.inr (Or.inl (by simp [hecl]))
            | none =>
              cases hnew : ((computeLandings false acc.dag (acc.machines m).main (acc.machines m).knownVersions).any fun rRec =>
                  rRec.change == ch && rRec.live &&
                  match commitVersionInfo acc.dag rRec.ver with | some (_, rSeq, _, _) => decide (vs < rSeq) | none => false) with
              | true =>
                have hnoop : kernelLandVersion {} acc m ver = acc := by
                  unfold kernelLandVersion; dsimp only
                  simp only [hkv, hvi, hfc, hecl, Option.isSome_none, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
                  by_cases hlv0 : liveVersion false acc.dag (acc.machines m).main ch ver = true
                  · simp only [hlv0, ↓reduceIte]
                  · simp only [Bool.eq_false_iff.mpr hlv0, Bool.false_eq_true, ↓reduceIte]
                    simp; intro hcontra; exfalso
                    rw [List.any_eq_true] at hnew; rcases hnew with ⟨x, hx, hxc⟩
                    rw [Bool.and_eq_true, Bool.and_eq_true, beq_iff_eq] at hxc
                    have h0 := hcontra x hx hxc.1.1 hxc.1.2
                    cases hxv : commitVersionInfo acc.dag x.ver with
                    | none => rw [hxv] at hxc; cases hxc.2
                    | some p => rw [hxv] at hxc h0; exact Bool.noConfusion (hxc.2.symm.trans h0)
                right; right; right; rw [hnoop, hvi]; dsimp only; rw [hfc]; dsimp only
                exact Or.inr (Or.inr hnew)
              | false =>
                rcases kernelLandVersion_records_req hkv hvi hfc hecl hnew with hlv | ⟨req, hreq, hrv, hrm⟩
                · have hvi' : commitVersionInfo (kernelLandVersion {} acc m ver).dag ver = some (ch, vs, ow, base) := by
                    rw [commitVersionInfo_prefix (kernelLandVersion_dagPrefix {} acc m ver)
                      (hacc.knownVerLt m ver (List.contains_iff_mem.mp hkv))]; exact hvi
                  have hfc' := kernelLandVersion_preserves_open {} acc m ver hfc hecl
                  right; right; right; rw [hvi']; dsimp only; rw [hfc']; dsimp only
                  exact Or.inl (kernelLandVersion_keeps_live hacc.toFullBasicInv m ver hlv)
                · right; left; rw [List.any_eq_true]
                  exact ⟨req, hreq, by
                    rw [Bool.and_eq_true, beq_iff_eq.mpr hrv, hrm]
                    exact ⟨rfl, isAncestor_mono_prefix hacc.dagWf (kernelLandVersion_dagPrefix {} acc m ver) hentryAcc⟩⟩
  have hfold : ∀ (done todo : List (CommitId × CommitId × CommitId × CommitId)) (acc : State),
      (∀ it ∈ done, it ∈ revs) → (∀ it ∈ todo, it ∈ revs) →
      TrunkInv acc → LandOnlyExt s.dag acc.dag sh (acc.machines m).main →
      acc.remote = s.remote → (∀ m', m' ≠ m → acc.machines m' = s.machines m') →
      (∀ m', machineReady s m' → machineReady acc m') → LandedReconciled acc m →
      (∀ r tL v eC, (r, tL, v, eC) ∈ done → ItemSettledAt acc m (acc.machines m).main tL v eC) →
      let fin := todo.foldl stepFn acc
      TrunkInv fin ∧ LandOnlyExt s.dag fin.dag sh (fin.machines m).main ∧
      fin.remote = s.remote ∧ (∀ m', m' ≠ m → fin.machines m' = s.machines m') ∧
      (∀ m', machineReady s m' → machineReady fin m') ∧ LandedReconciled fin m ∧
      (∀ r tL v eC, (r, tL, v, eC) ∈ done ++ todo → ItemSettledAt fin m (fin.machines m).main tL v eC) := by
    intro done todo; induction todo generalizing done with
    | nil =>
      intro acc _ _ hacc hext hremA hothA hreadyA hrecA hdone
      rw [List.append_nil]; exact ⟨hacc, hext, hremA, hothA, hreadyA, hrecA, hdone⟩
    | cons it rest ih =>
      intro acc hdoneIn htodoIn hacc hext hremA hothA hreadyA hrecA hdone
      rcases it with ⟨r, tL, v, eC⟩
      have ⟨ht1, hext1, hrem1, hoth1, hon1, hnf1, hnd1, hsite1, hkv1, hreq1, hrec1, hchCl1, hchNo1⟩ :=
        hstepOne acc (r, tL, v, eC) hacc hrecA
      have hready1 : ∀ m', machineReady s m' → machineReady (stepFn acc (r, tL, v, eC)) m' := by
        intro m' hm'; have hrm := hreadyA m' hm'
        by_cases heq : m' = m
        · subst heq; exact ⟨hon1.trans hrm.1, hnf1.trans hrm.2.1, hnd1.trans hrm.2.2.1,
            fun rs hrs => by rw [hrem1] at hrs; rw [hsite1]; exact hrm.2.2.2 rs hrs⟩
        · exact ⟨by rw [hoth1 m' heq]; exact hrm.1, by rw [hoth1 m' heq]; exact hrm.2.1,
            by rw [hoth1 m' heq]; exact hrm.2.2.1,
            fun rs hrs => by rw [hrem1] at hrs; rw [hoth1 m' heq]; exact hrm.2.2.2 rs hrs⟩
      have hext01 := landOnlyExt_trans hacc.dagWf ht1.dagWf (ht.sharedLt sh hrem) (hacc.mainLt m) hext hext1
      have hdone1 : ∀ r0 tL0 v0 eC0, (r0, tL0, v0, eC0) ∈ done ++ [(r, tL, v, eC)] →
          ItemSettledAt (stepFn acc (r, tL, v, eC)) m ((stepFn acc (r, tL, v, eC)).machines m).main tL0 v0 eC0 := by
        intro r0 tL0 v0 eC0 hmem0; rw [List.mem_append, List.mem_singleton] at hmem0
        rcases hmem0 with hD | hEq
        · have hmemAcc := (landOnlyExt_pendingSyncReverts_mem ht.dagWf hacc.dagWf ht.revertTargets (ht.sharedLt sh hrem) hext m).mpr (hdoneIn _ hD)
          have ⟨_, ⟨ch0, hcl0⟩, _, _⟩ := mem_pendingSyncReverts_props hmemAcc
          have ht0 : tL0 < acc.dag.length := by
            unfold commitLanding at hcl0; cases h0 : acc.dag[tL0]? with
            | none => rw [h0] at hcl0; cases hcl0 | some _ => exact (List.getElem?_eq_some_iff.mp h0).1
          exact itemSettledAt_transport hacc ht1 (hacc.mainLt m) ht0 (trunkInv_commitLanding_verLt hacc hcl0)
            hext1 hkv1 hreq1 hchCl1 hchNo1 (hdone r0 tL0 v0 eC0 hD)
        · injection hEq with h1' h2'; injection h2' with h3' h4'; injection h4' with h5' h6'
          subst h1'; subst h3'; subst h5'; subst h6'
          exact hsettledItem acc r0 tL0 v0 eC0 hacc (htodoIn _ (List.Mem.head _)) hext
      have hrecCall := ih (done ++ [(r, tL, v, eC)]) (stepFn acc (r, tL, v, eC))
        (fun x hx => by rw [List.mem_append, List.mem_singleton] at hx; rcases hx with hD | rfl; exact hdoneIn x hD; exact htodoIn _ (List.Mem.head _))
        (fun x hx => htodoIn x (List.Mem.tail _ hx))
        ht1 hext01 (hrem1.trans hremA) (fun m' hne => (hoth1 m' hne).trans (hothA m' hne))
        hready1 hrec1 hdone1
      simpa [List.foldl_cons, List.append_assoc] using hrecCall
  have hres := hfold [] revs s (fun _ h => by cases h) (fun _ h => h) ht
    (by rw [hmain]; exact landOnlyExt_refl _ _) rfl (fun _ _ => rfl) (fun _ h => h) hrec (fun _ _ _ _ h => by cases h)
  rw [hs1Eq]
  refine ⟨hres.1, hres.2.1, hres.2.2.1, hres.2.2.2.1, hres.2.2.2.2.1, hres.2.2.2.2.2.1, fun r tL v eC hmem => ?_⟩
  exact hres.2.2.2.2.2.2 r tL v eC
    ((landOnlyExt_pendingSyncReverts_mem ht.dagWf hres.1.dagWf ht.revertTargets (ht.sharedLt sh hrem) hres.2.1 m).mp hmem)

theorem inspectSelfSheet_reqLog_eq {s : State} {m : MachineId} (hself : selfSheetOk s m) :
    (inspectSelfSheet {} s m (s.machines m)).1.reqLog = (s.machines m).reqLog := by
  unfold inspectSelfSheet; cases hr : findRemoteSheet s.remote.sheets m with
  | none => rfl | some rs => rcases hself rs hr with ⟨sh0, rfl, hsite⟩; simp [hsite]

theorem trunkSyncRound_fast_forward_ext {s : State} (ht : TrunkInv s) {m : MachineId}
    {sh sh' : CommitId} (hrem : s.remote.shared = some sh') (hm : machineReady s m)
    (hmain : (s.machines m).main = sh) (hext : LandOnlyExt s.dag s.dag sh sh') (hrec : LandedReconciled s m) :
    let s' := run {} s (trunkSyncRound m)
    s'.dag = s.dag ∧ s'.remote.shared = some sh' ∧ (s'.machines m).main = sh' ∧
    (s'.machines m).knownVersions = (s.machines m).knownVersions ∧
    (s'.machines m).reqLog = (s.machines m).reqLog ∧ LandedReconciled s' m ∧
    (∀ ch e, findChange (s.machines m).changes ch = some e →
      ∃ e', findChange (s'.machines m).changes ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true)) ∧
    (∀ ch, findChange (s.machines m).changes ch = none → findChange (s'.machines m).changes ch = none) := by
  rcases hm with ⟨hon, hnf, hnd, hself⟩
  rcases inspectSelfSheet_of_ready hself with ⟨hinOk, hinMain, hinCh, hinKv, hinOn, hinFg, hinDup, hinSite, _⟩
  have hinReq := inspectSelfSheet_reqLog_eq hself
  let s1 := doSyncPull {} s m
  have hs1 : s1.dag = s.dag ∧ s1.remote = s.remote ∧ (s1.machines m).main = sh ∧
      (s1.machines m).changes = (s.machines m).changes ∧ (s1.machines m).knownVersions = (s.machines m).knownVersions ∧
      (s1.machines m).reqLog = (s.machines m).reqLog ∧ (s1.machines m).online = true ∧
      (s1.machines m).forgotten = false ∧ (s1.machines m).dupMachine = false ∧
      (s1.machines m).site = (s.machines m).site ∧ (s1.machines m).sync.lastShared = some sh' := by
    dsimp only [s1]; unfold doSyncPull
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
      hinOk, updMachine_same, hinMain, hinCh, hinKv, hinOn, hinFg, hinDup, hinSite, hinReq, hrem, hmain]
    exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
  rcases hs1 with ⟨h1d, h1r, h1m, h1ch, h1kv, h1req, h1on, h1fg, h1dup, h1site, h1ls⟩
  let s2 := doSyncComputeMerge {} s1 m
  have hs2 : s2.dag = s.dag ∧ s2.remote = s.remote ∧ (s2.machines m).main = sh ∧
      (s2.machines m).changes = (s.machines m).changes ∧ (s2.machines m).knownVersions = (s.machines m).knownVersions ∧
      (s2.machines m).reqLog = (s.machines m).reqLog ∧ (s2.machines m).online = true ∧
      (s2.machines m).forgotten = false ∧ (s2.machines m).dupMachine = false ∧
      (s2.machines m).site = (s.machines m).site ∧ (s2.machines m).sync.lastShared = some sh' ∧
      (s2.machines m).sync.pendingMerge = none := by
    dsimp only [s2]; unfold doSyncComputeMerge
    simp only [h1fg, h1dup, h1ls, h1d, h1m, Bool.or_false, Bool.false_eq_true, ↓reduceIte]
    by_cases heq : sh = sh'
    · simp only [heq, beq_self_eq_true, ↓reduceIte, updMachine_same, h1r, h1ch, h1kv, h1req, h1on, h1site]
      exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
    · have hnotS : isAncestor s.dag sh' sh = false := by
        cases h0 : isAncestor s.dag sh' sh; rfl; exact absurd (isAncestor_antisymm ht.dagWf hext.2.1 h0) heq
      simp only [beq_false_of_ne heq, hnotS, hext.2.1, Bool.false_and, Bool.false_eq_true, ↓reduceIte,
        updMachine_same, h1r, h1ch, h1kv, h1req, h1on, h1site]
      exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
  rcases hs2 with ⟨h2d, h2r, h2m, h2ch, h2kv, h2req, h2on, h2fg, h2dup, h2site, h2ls, h2pm⟩
  have hpt2 : pushTargetOf s2 m = none := by
    unfold pushTargetOf; dsimp only; rw [h2pm, h2ls, h2d, h2m]
    by_cases heq : sh = sh'; simp [heq]
    have hnotS : isAncestor s.dag sh' sh = false := by
      cases h0 : isAncestor s.dag sh' sh; rfl; exact absurd (isAncestor_antisymm ht.dagWf hext.2.1 h0) heq
    simp [hnotS]
  have hself2 : selfSheetOk s2 m := fun rs hrs => by rw [h2r] at hrs; rw [h2site]; exact hself rs hrs
  rcases inspectSelfSheet_of_ready hself2 with ⟨hin2Ok, hin2Main, hin2Ch, hin2Kv, _, hin2Fg, hin2Dup, _, _⟩
  have hin2Req := inspectSelfSheet_reqLog_eq hself2
  let s3 := doSyncPush {} s2 m false
  have hs3 : s3.dag = s.dag ∧ s3.remote.shared = some sh' ∧ (s3.machines m).main = sh ∧
      (s3.machines m).changes = (s.machines m).changes ∧ (s3.machines m).knownVersions = (s.machines m).knownVersions ∧
      (s3.machines m).reqLog = (s.machines m).reqLog ∧ (s3.machines m).forgotten = false ∧
      (s3.machines m).dupMachine = false ∧ (s3.machines m).sync.lastShared = some sh' := by
    dsimp only [s3]; unfold doSyncPush
    simp only [h2on, h2fg, h2dup, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hin2Ok, hpt2]
    split <;> (simp only [updMachine_same, hin2Main, hin2Ch, hin2Kv, hin2Fg, hin2Dup, hin2Req,
      h2d, h2r, hrem, h2m, h2ch, h2kv, h2req, h2fg, h2dup, h2ls]; exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩)
  rcases hs3 with ⟨h3d, h3r, h3m, h3ch, h3kv, h3req, h3fg, h3dup, h3ls⟩
  change (doSyncAdvanceLocal {} s3 m).dag = s.dag ∧ (doSyncAdvanceLocal {} s3 m).remote.shared = some sh' ∧
    ((doSyncAdvanceLocal {} s3 m).machines m).main = sh' ∧ ((doSyncAdvanceLocal {} s3 m).machines m).knownVersions = (s.machines m).knownVersions ∧
    ((doSyncAdvanceLocal {} s3 m).machines m).reqLog = (s.machines m).reqLog ∧ LandedReconciled (doSyncAdvanceLocal {} s3 m) m ∧
    (∀ ch e, findChange (s.machines m).changes ch = some e → ∃ e', findChange ((doSyncAdvanceLocal {} s3 m).machines m).changes ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true)) ∧
    (∀ ch, findChange (s.machines m).changes ch = none → findChange ((doSyncAdvanceLocal {} s3 m).machines m).changes ch = none)
  unfold doSyncAdvanceLocal kernelAdvanceShared
  simp only [h3fg, h3dup, h3ls, h3d, h3m, hext.2.1, Bool.or_false, Bool.false_and, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  by_cases heq : sh = sh'
  · simp only [heq, beq_self_eq_true, ↓reduceIte, h3d, h3r, h3m, h3kv, h3req]
    refine ⟨trivial, trivial, trivial, trivial, trivial, ?_, fun _ e h => ⟨e, by rw [h3ch]; exact h, id⟩, fun _ h => by rw [h3ch]; exact h⟩
    intro e he hcl
    have hrec0 : ∀ e ∈ (s.machines m).changes, e.closed = some .landed → changeHasAnyTrunkLiveLanding false s.dag sh e.id = true := by
      rw [← hmain]; exact hrec
    rw [h3ch] at he; rw [h3d, h3m]; exact hrec0 e he hcl
  · simp only [beq_false_of_ne heq, Bool.false_eq_true, ↓reduceIte, h3r, updMachine_same, h3kv, h3req]
    have hrec3 : ∀ e ∈ (s3.machines m).changes, e.closed = some .landed → changeHasAnyTrunkLiveLanding false s.dag sh e.id = true := by
      rw [h3ch]; rw [← hmain]; exact hrec
    have hrc := reconcileChangesOnMain_preserves_closed_of_reconciled ht.dagWf ht.dagWf ht.revertTargets
      (by rw [← hmain]; exact ht.mainLt m) hext hrec3
    refine ⟨trivial, trivial, rfl, rfl, rfl,
      fun e he hcl => by
        simp only [updMachine_same] at he ⊢
        have hlr := reconcileChangesOnMain_landedReconciled s.dag
          { s3.machines m with main := sh', knownVersions := (s.machines m).knownVersions, reqLog := (s.machines m).reqLog, forgotten := false, dupMachine := false } e
        exact hlr he hcl,
      fun ch e h => by rw [← h3ch] at h; exact hrc.1 ch e h, fun ch h => by rw [← h3ch] at h; exact hrc.2 ch h⟩

theorem trunkSyncRound_push_ahead {s : State} {m : MachineId} {sh sh' : CommitId}
    (hrem : s.remote.shared = some sh) (hm : machineReady s m)
    (hmain : (s.machines m).main = sh') (hanc : isAncestor s.dag sh sh' = true) :
    let s' := run {} s (trunkSyncRound m)
    s'.dag = s.dag ∧ s'.remote.shared = some sh' ∧ (s'.machines m).main = sh' ∧
    (s'.machines m).changes = (s.machines m).changes ∧
    (s'.machines m).knownVersions = (s.machines m).knownVersions ∧
    (s'.machines m).reqLog = (s.machines m).reqLog := by
  rcases hm with ⟨hon, hnf, hnd, hself⟩
  rcases inspectSelfSheet_of_ready hself with ⟨hinOk, hinMain, hinCh, hinKv, hinOn, hinFg, hinDup, hinSite, _⟩
  have hinReq := inspectSelfSheet_reqLog_eq hself
  let s1 := doSyncPull {} s m
  have hs1 : s1.dag = s.dag ∧ s1.remote = s.remote ∧ (s1.machines m).main = sh' ∧
      (s1.machines m).changes = (s.machines m).changes ∧ (s1.machines m).knownVersions = (s.machines m).knownVersions ∧
      (s1.machines m).reqLog = (s.machines m).reqLog ∧ (s1.machines m).online = true ∧
      (s1.machines m).forgotten = false ∧ (s1.machines m).dupMachine = false ∧
      (s1.machines m).site = (s.machines m).site ∧ (s1.machines m).sync.lastShared = some sh := by
    dsimp only [s1]; unfold doSyncPull
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
      hinOk, updMachine_same, hinMain, hinCh, hinKv, hinReq, hinOn, hinFg, hinDup, hinSite, hrem, hmain]
    exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
  rcases hs1 with ⟨h1d, h1r, h1m, h1ch, h1kv, h1req, h1on, h1fg, h1dup, h1site, h1ls⟩
  let s2 := doSyncComputeMerge {} s1 m
  let s3 := doSyncPush {} s2 m false
  by_cases heq : sh' = sh
  · have hs2 : s2.dag = s.dag ∧ s2.remote = s.remote ∧ (s2.machines m).main = sh' ∧
        (s2.machines m).changes = (s.machines m).changes ∧ (s2.machines m).knownVersions = (s.machines m).knownVersions ∧
        (s2.machines m).reqLog = (s.machines m).reqLog ∧ (s2.machines m).online = true ∧
        (s2.machines m).forgotten = false ∧ (s2.machines m).dupMachine = false ∧
        (s2.machines m).site = (s.machines m).site ∧ (s2.machines m).sync.lastShared = some sh' ∧
        (s2.machines m).sync.pendingMerge = none := by
      dsimp only [s2]; unfold doSyncComputeMerge
      simp only [h1fg, h1dup, h1ls, h1m, heq, beq_self_eq_true, Bool.or_false, Bool.false_eq_true, ↓reduceIte,
        updMachine_same, h1d, h1r, h1ch, h1kv, h1req, h1on, h1site]
      exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
    rcases hs2 with ⟨h2d, h2r, h2m, h2ch, h2kv, h2req, h2on, h2fg, h2dup, h2site, h2ls, h2pm⟩
    have hpt2 : pushTargetOf s2 m = none := by unfold pushTargetOf; dsimp only; rw [h2pm, h2ls, h2m]; simp
    have hself2 : selfSheetOk s2 m := fun rs hrs => by rw [h2r] at hrs; rw [h2site]; exact hself rs hrs
    rcases inspectSelfSheet_of_ready hself2 with ⟨hin2Ok, hin2Main, hin2Ch, hin2Kv, _, hin2Fg, hin2Dup, _, _⟩
    have hin2Req := inspectSelfSheet_reqLog_eq hself2
    have hs3 : s3.dag = s.dag ∧ s3.remote.shared = some sh' ∧ (s3.machines m).main = sh' ∧
        (s3.machines m).changes = (s.machines m).changes ∧ (s3.machines m).knownVersions = (s.machines m).knownVersions ∧
        (s3.machines m).reqLog = (s.machines m).reqLog ∧ (s3.machines m).forgotten = false ∧
        (s3.machines m).dupMachine = false ∧ (s3.machines m).sync.lastShared = some sh' := by
      dsimp only [s3]; unfold doSyncPush
      simp only [h2on, h2fg, h2dup, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hin2Ok, hpt2]
      split <;> (simp only [updMachine_same, hin2Main, hin2Ch, hin2Kv, hin2Req, hin2Fg, hin2Dup,
        h2d, h2r, hrem, heq, h2m, h2ch, h2kv, h2req, h2fg, h2dup, h2ls]; exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩)
    rcases hs3 with ⟨h3d, h3r, h3m, h3ch, h3kv, h3req, h3fg, h3dup, h3ls⟩
    change (doSyncAdvanceLocal {} s3 m).dag = s.dag ∧ (doSyncAdvanceLocal {} s3 m).remote.shared = some sh' ∧
      ((doSyncAdvanceLocal {} s3 m).machines m).main = sh' ∧ ((doSyncAdvanceLocal {} s3 m).machines m).changes = (s.machines m).changes ∧
      ((doSyncAdvanceLocal {} s3 m).machines m).knownVersions = (s.machines m).knownVersions ∧
      ((doSyncAdvanceLocal {} s3 m).machines m).reqLog = (s.machines m).reqLog
    unfold doSyncAdvanceLocal kernelAdvanceShared
    simp only [h3fg, h3dup, h3ls, h3m, beq_self_eq_true, Bool.or_false, Bool.false_and, Bool.true_or,
      Bool.false_eq_true, ↓reduceIte, h3d, h3r, h3ch, h3kv, h3req]
    exact ⟨trivial, trivial, trivial, trivial, trivial, trivial⟩
  · have hs2 : s2.dag = s.dag ∧ s2.remote = s.remote ∧ (s2.machines m).main = sh' ∧
        (s2.machines m).changes = (s.machines m).changes ∧ (s2.machines m).knownVersions = (s.machines m).knownVersions ∧
        (s2.machines m).reqLog = (s.machines m).reqLog ∧ (s2.machines m).online = true ∧
        (s2.machines m).forgotten = false ∧ (s2.machines m).dupMachine = false ∧
        (s2.machines m).site = (s.machines m).site ∧ (s2.machines m).sync.pendingMerge = some sh' := by
      dsimp only [s2]; unfold doSyncComputeMerge
      simp only [h1fg, h1dup, h1ls, h1d, h1m, beq_false_of_ne heq, hanc, Bool.or_false, Bool.false_eq_true, ↓reduceIte,
        updMachine_same, h1r, h1ch, h1kv, h1req, h1on, h1site]
      exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
    rcases hs2 with ⟨h2d, h2r, h2m, h2ch, h2kv, h2req, h2on, h2fg, h2dup, h2site, h2pm⟩
    have hpt2 : pushTargetOf s2 m = some sh' := by unfold pushTargetOf; dsimp only; rw [h2pm]
    have hself2 : selfSheetOk s2 m := fun rs hrs => by rw [h2r] at hrs; rw [h2site]; exact hself rs hrs
    rcases inspectSelfSheet_of_ready hself2 with ⟨hin2Ok, hin2Main, hin2Ch, hin2Kv, _, hin2Fg, hin2Dup, _, _⟩
    have hin2Req := inspectSelfSheet_reqLog_eq hself2
    have hs3 : s3.dag = s.dag ∧ s3.remote.shared = some sh' ∧ (s3.machines m).main = sh' ∧
        (s3.machines m).changes = (s.machines m).changes ∧ (s3.machines m).knownVersions = (s.machines m).knownVersions ∧
        (s3.machines m).reqLog = (s.machines m).reqLog ∧ (s3.machines m).forgotten = false ∧
        (s3.machines m).dupMachine = false ∧ (s3.machines m).sync.lastShared = some sh' := by
      dsimp only [s3]; unfold doSyncPush
      simp only [h2on, h2fg, h2dup, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
        hin2Ok, hpt2, h2r, hrem, h2d, hanc]
      split <;> (simp only [updMachine_same, hin2Main, hin2Ch, hin2Kv, hin2Req, hin2Fg, hin2Dup,
        h2m, h2ch, h2kv, h2req, h2fg, h2dup]; exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩)
    rcases hs3 with ⟨h3d, h3r, h3m, h3ch, h3kv, h3req, h3fg, h3dup, h3ls⟩
    change (doSyncAdvanceLocal {} s3 m).dag = s.dag ∧ (doSyncAdvanceLocal {} s3 m).remote.shared = some sh' ∧
      ((doSyncAdvanceLocal {} s3 m).machines m).main = sh' ∧ ((doSyncAdvanceLocal {} s3 m).machines m).changes = (s.machines m).changes ∧
      ((doSyncAdvanceLocal {} s3 m).machines m).knownVersions = (s.machines m).knownVersions ∧
      ((doSyncAdvanceLocal {} s3 m).machines m).reqLog = (s.machines m).reqLog
    unfold doSyncAdvanceLocal kernelAdvanceShared
    simp only [h3fg, h3dup, h3ls, h3m, beq_self_eq_true, Bool.or_false, Bool.false_and, Bool.true_or,
      Bool.false_eq_true, ↓reduceIte, h3d, h3r, h3ch, h3kv, h3req]
    exact ⟨trivial, trivial, trivial, trivial, trivial, trivial⟩

end Multi
