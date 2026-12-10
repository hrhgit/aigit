import AigitFormal.Multi.ConvergeFullAux

/-!
# Multi-machine protocol: Full-Round Convergence (F-18) & Multi-Round Race Progress (F-26)

Proves:
* `MultiRoundRun` & `multi_round_race_progress` (Property 8, F-26): across any `k` consecutive
  rounds with arbitrary environment activity exposing a clean machine ahead/diverged from
  `remote.shared` (even if it loses races and rolls back), `remote.shared` strictly advances
  at least `k` times (`sh + k ≤ shFin`).
* `converge_all_full_rounds` (Property 2, F-18): full-round convergence INCLUDING
  `syncReenqueueReverted` — starting from any clean, `LandedReconciled` state, after ANY fair
  trunk-sync schedule converges all machines to a common `sh1`, one finite sweep of full
  re-enqueue + fast-forward rounds brings every `m ∈ ms` to the same shared commit `shFin` AND
  a complete re-enqueue fixed point (`doSyncReenqueueReverted {} (step {} sFin (.syncPull m)) m = step {} sFin (.syncPull m)`).
-/

namespace Multi

/-! ## Property 8 (F-26): Multi-round progress across consecutive rounds with losers -/

/-- Multi-round execution trace alternating an environment step `env i` (new local landings,
concurrent pushes, etc.) with finite normal `trunkSyncRound`s. -/
inductive MultiRoundRun (env : Nat → State → State) : Nat → State → State → Prop where
  | zero (s : State) : MultiRoundRun env 0 s s
  | succ {k : Nat} {s sMid sFin : State} (m : MachineId) (n : Nat) :
      sMid = run {} (env k s) (List.replicate n (trunkSyncRound m)).flatten →
      MultiRoundRun env k sMid sFin →
      MultiRoundRun env (k + 1) s sFin

/-- **Property 8 (F-26, multi-round progress)**: across any `k` consecutive rounds where before
each round an environment step leaves at least one ready, clean machine ahead of or diverged from
`remote.shared` (even if it loses races and must roll back), `remote.shared` strictly advances at
least `k` times (`sh + k ≤ shFin` with `isAncestor sFin.dag sh shFin = true`). -/
theorem multi_round_race_progress (env : Nat → State → State)
    (henv : ∀ i s sh, TrunkInv s → s.remote.shared = some sh →
      let sE := env i s
      TrunkInv sE ∧ DagPrefix s.dag sE.dag ∧
      ∃ shE m, sE.remote.shared = some shE ∧ isAncestor sE.dag sh shE = true ∧
        machineReady sE m ∧
        isAncestor sE.dag (sE.machines m).main shE = false ∧
        hasHumanCommitInSegment sE.dag (mergeBase sE.dag shE (sE.machines m).main) (sE.machines m).main = false ∧
        (sE.machines m).preLandBlocksRollback = false) :
    ∀ (k : Nat) (s : State) (sh : CommitId),
      TrunkInv s → s.remote.shared = some sh →
      ∃ (sFin : State) (shFin : CommitId),
        MultiRoundRun env k s sFin ∧ DagPrefix s.dag sFin.dag ∧
        TrunkInv sFin ∧ sFin.remote.shared = some shFin ∧
        isAncestor sFin.dag sh shFin = true ∧ sh + k ≤ shFin := by
  intro k; induction k with
  | zero =>
    intro s sh ht hrem
    exact ⟨s, sh, .zero s, DagPrefix.refl _, ht, hrem, isAncestor_refl _ sh, Nat.le_refl _⟩
  | succ k ih =>
    intro s sh ht hrem
    have ⟨htE, hpE, shE, m, hshE, hshAncE, hmE, hnotAncE, hnoHumE, hnoBlE⟩ := henv k s sh ht hrem
    have ⟨n, _, htMid, shMid, hshMid, hneMid, hancMid⟩ :=
      race_round_progress_with_losers htE hshE hmE hnotAncE hnoHumE hnoBlE
    let sMid := run {} (env k s) (List.replicate n (trunkSyncRound m)).flatten
    have hpMid : DagPrefix (env k s).dag sMid.dag := run_dagPrefix {} _ _
    have hshMidAnc : isAncestor sMid.dag sh shMid = true :=
      isAncestor_trans htMid.dagWf
        (by rwa [isAncestor_prefix htE.dagWf hpMid (htE.sharedLt shE hshE)]) hancMid
    have hltE : sh ≤ shE := isAncestor_le htE.dagWf hshAncE
    have hltMid : shE < shMid := Nat.lt_of_le_of_ne (isAncestor_le htMid.dagWf hancMid) hneMid.symm
    have ⟨sFin, shFin, hrunFin, hpFin, htFin, hshFin, hancFin, haddFin⟩ := ih sMid shMid htMid hshMid
    have hancTotal : isAncestor sFin.dag sh shFin = true :=
      isAncestor_trans htFin.dagWf
        (by rwa [isAncestor_prefix htMid.dagWf hpFin (htMid.sharedLt shMid hshMid)]) hancFin
    exact ⟨sFin, shFin, .succ m n rfl hrunFin,
      DagPrefix.trans (DagPrefix.trans hpE hpMid) hpFin,
      htFin, hshFin, hancTotal, by omega⟩

/-! ## Property 2 (F-18): Full-round convergence including `syncReenqueueReverted` -/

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
          rw [hmain]
          rcases hset r targetL ver entryC (hrs _ (List.Mem.head _)) with hlv | hask | hnotKv | hguard
          · simp [hlv]
          · simp [hask]
          · split; · rfl
            unfold kernelLandVersion; simp [hnotKv]
          · split
            · rfl
            · unfold kernelLandVersion; dsimp only; split
              · rfl
              · cases hvi : commitVersionInfo s.dag ver with
                | none => rfl
                | some info =>
                  rcases info with ⟨ch, vs, _, _⟩; rw [hvi] at hguard
                  cases hfc : findChange (s.machines m).changes ch with
                  | none => rfl
                  | some e =>
                    rw [hfc] at hguard; dsimp only; split
                    · rfl
                    · rcases hguard with hcl | hnew
                      · simp [hcl]
                      · split
                        · rfl
                        · rw [hmain]; simp [hnew]
        rw [hstepId]; exact ih (fun x hx => hrs x (List.Mem.tail _ hx))
    exact hfold _ (fun _ h => h)

private theorem landOnlyExt_preserves_settled {s s' : State}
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
  have hmem := (landOnlyExt_pendingSyncReverts_mem ht.dagWf ht'.dagWf ht.revertTargetsLt hshLt hext m).mp hmem'
  have ⟨_, hcl, _, _⟩ := mem_pendingSyncReverts_props ht.dagWf hmem
  have htlLt : targetL < s.dag.length := by
    unfold commitLanding at hcl; cases h0 : s.dag[targetL]? with
    | none => rw [h0] at hcl; cases hcl
    | some _ => exact (List.getElem?_eq_some_iff.mp h0).1
  exact itemSettledAt_transport ht ht' hshLt htlLt (ht.landVerLt targetL _ ver hcl) hext
    hkv hreq hchClosed hchNone (hset r targetL ver entryC hmem)

private theorem doSyncReenqueueReverted_settles {s : State} (ht : TrunkInv s) {m : MachineId} {sh : CommitId}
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
    unfold doSyncReenqueueReverted; simp only [hnf, hnd, hls, hmain, Bool.or_false, Bool.false_eq_true, ↓reduceIte]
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
        split; · exact htriv
        split; · exact htriv
        rename_i ch _ _ _ _; split; · exact htriv
        split; · exact htriv
        split; · exact htriv
        split; · exact htriv
        split; · exact htriv
        split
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
            have hrc := reconcileChangesOnMain_preserves_closed_of_reconciled hacc.dagWf hwf' hacc.revertTargetsLt
              (hacc.mainLt m) hext hrecA
            exact ⟨fun e he hcl => by simp only [updMachine_same] at he ⊢; exact reconcileChangesOnMain_landedReconciled _ _ e he hcl,
              fun ch0 e0 h0 => by simp only [updMachine_same]; exact hrc.1 ch0 e0 h0,
              fun ch0 h0 => by simp only [updMachine_same]; exact hrc.2 ch0 h0⟩
      exact ⟨ht', hkl.1, hkl.2.1, hkl.2.2.1, hkl.2.2.2.1, hkl.2.2.2.2.1, hkl.2.2.2.2.2.1, hkl.2.2.2.2.2.2.1,
        hkl.2.2.2.2.2.2.2.2.1, hkl.2.2.2.2.2.2.2.2.2, hrecCh.1, hrecCh.2.1, hrecCh.2.2⟩
  have hsettledItem : ∀ (acc : State) (r targetL ver entryC : CommitId),
      TrunkInv acc → (r, targetL, ver, entryC) ∈ revs → LandOnlyExt s.dag acc.dag sh (acc.machines m).main →
      ItemSettledAt (stepFn acc (r, targetL, ver, entryC)) m ((stepFn acc (r, targetL, ver, entryC)).machines m).main targetL ver entryC := by
    intro acc r targetL ver entryC hacc hmem hext
    have ⟨_, hcl, _, hentry⟩ := mem_pendingSyncReverts_props ht.dagWf hmem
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
          have hnoop : kernelLandVersion {} acc m ver = acc := by unfold kernelLandVersion; simp [hkv, hvi]
          right; right; right; rw [hnoop, hvi]; trivial
        | some info =>
          rcases info with ⟨ch, vs, _, _⟩
          cases hfc : findChange (acc.machines m).changes ch with
          | none =>
            have hnoop : kernelLandVersion {} acc m ver = acc := by unfold kernelLandVersion; simp [hkv, hvi, hfc]
            right; right; right; rw [hnoop, hvi, hfc]; trivial
          | some e =>
            cases hecl : e.closed with
            | some _ =>
              have hnoop : kernelLandVersion {} acc m ver = acc := by
                unfold kernelLandVersion; dsimp only
                simp only [hkv, hvi, hfc, hecl, Option.isSome_some, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
                split <;> rfl
              right; right; right; rw [hnoop, hvi, hfc]; exact Or.inl (by simp [hecl])
            | none =>
              cases hnew : ((computeLandings false acc.dag (acc.machines m).main (acc.machines m).knownVersions).any fun rRec =>
                  rRec.change == ch && rRec.live &&
                  match commitVersionInfo acc.dag rRec.ver with | some (_, rSeq, _, _) => decide (vs < rSeq) | none => false) with
              | true =>
                have hnoop : kernelLandVersion {} acc m ver = acc := by
                  unfold kernelLandVersion; dsimp only
                  simp only [hkv, hvi, hfc, hecl, hnew, Option.isSome_none, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
                  split <;> rfl
                right; right; right; rw [hnoop, hvi, hfc]; exact Or.inr hnew
              | false =>
                rcases kernelLandVersion_records_req hkv hvi hfc hecl hnew with hlv | ⟨req, hreq, hrv, hrm⟩
                · left
                  have htLt : targetL < s.dag.length := by
                    unfold commitLanding at hcl; cases h0 : s.dag[targetL]? with
                    | none => rw [h0] at hcl; cases hcl | some _ => exact (List.getElem?_eq_some_iff.mp h0).1
                  have hclAcc : commitLanding acc.dag targetL = some (ch, ver) := by
                    rcases h0 : commitLanding s.dag targetL with _ | ⟨ch0, v0⟩
                    · rw [h0] at hcl; cases hcl
                    · rw [h0] at hcl; injection hcl with hp0; injection hp0 with _ hv0; subst hv0
                      have hclA0 : commitLanding acc.dag targetL = some (ch0, ver) := by rw [commitLanding_prefix hext.1 htLt]; exact h0
                      rcases hacc.landVerCh targetL ch0 ver hclA0 with ⟨_, _, _, hvi0⟩
                      rw [hvi] at hvi0; injection hvi0 with h1; injection h1 with h2 _; subst h2; exact hclA0
                  rw [commitLanding_prefix (kernelLandVersion_dagPrefix {} acc m ver) (Nat.lt_of_lt_of_le htLt hext.1.1), hclAcc]
                  exact kernelLandVersion_keeps_live hacc.toFullBasicInv m ver hlv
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
        · have hmemAcc := (landOnlyExt_pendingSyncReverts_mem ht.dagWf hacc.dagWf ht.revertTargetsLt (ht.sharedLt sh hrem) hext m).mpr (hdoneIn _ hD)
          have ⟨_, hcl0, _, _⟩ := mem_pendingSyncReverts_props hacc.dagWf hmemAcc
          have ht0 : tL0 < acc.dag.length := by
            unfold commitLanding at hcl0; cases h0 : acc.dag[tL0]? with
            | none => rw [h0] at hcl0; cases hcl0 | some _ => exact (List.getElem?_eq_some_iff.mp h0).1
          exact itemSettledAt_transport hacc ht1 (hacc.mainLt m) ht0 (hacc.landVerLt tL0 _ v0 hcl0)
            hext1 hkv1 hreq1 hchCl1 hchNo1 (hdone r0 tL0 v0 eC0 hD)
        · injection hEq with h1' h2'; injection h2' with h3' h4'; injection h4' with h5' h6'
          subst h1'; subst h3'; subst h5'; subst h6'
          exact hsettledItem acc r tL v eC hacc (htodoIn _ (List.Mem.head _)) hext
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
    ((landOnlyExt_pendingSyncReverts_mem ht.dagWf hres.1.dagWf ht.revertTargetsLt (ht.sharedLt sh hrem) hres.2.1 m).mp hmem)

/-! ## Fast-forward & re-enqueue sweep across `ms` -/

private theorem trunkSyncRound_fast_forward_ext {s : State} (ht : TrunkInv s) {m : MachineId}
    {sh sh' : CommitId} (hrem : s.remote.shared = some sh') (hm : machineReady s m)
    (hmain : (s.machines m).main = sh) (hext : LandOnlyExt s.dag s.dag sh sh') (hrec : LandedReconciled s m) :
    let s' := run {} s (trunkSyncRound m)
    s'.dag = s.dag ∧ s'.remote.shared = some sh' ∧ (s'.machines m).main = sh' ∧
    (s'.machines m).knownVersions = (s.machines m).knownVersions ∧
    (s'.machines m).reqLog = (s.machines m).reqLog ∧
    LandedReconciled s' m ∧
    (∀ ch e, findChange (s.machines m).changes ch = some e →
      ∃ e', findChange (s'.machines m).changes ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true)) ∧
    (∀ ch, findChange (s.machines m).changes ch = none → findChange (s'.machines m).changes ch = none) := by
  have hanc : isAncestor s.dag (s.machines m).main sh' = true := by rw [hmain]; exact hext.2.1
  have hff := trunkSyncRound_fast_forward ht hrem hm hanc
  rcases hm with ⟨hon, hnf, hnd, hself⟩
  rcases inspectSelfSheet_of_ready hself with ⟨hinOk, hinMain, hinCh, hinKv, hinOn, hinFg, hinDup, hinSite, _⟩
  let s1 := doSyncPull {} s m
  have hs1 : s1.dag = s.dag ∧ s1.remote = s.remote ∧ (s1.machines m).main = sh ∧
      (s1.machines m).changes = (s.machines m).changes ∧ (s1.machines m).knownVersions = (s.machines m).knownVersions ∧
      (s1.machines m).reqLog = (s.machines m).reqLog ∧ (s1.machines m).online = true ∧
      (s1.machines m).forgotten = false ∧ (s1.machines m).dupMachine = false ∧
      (s1.machines m).site = (s.machines m).site ∧ (s1.machines m).sync.lastShared = some sh' := by
    have hreq : (inspectSelfSheet {} s m (s.machines m)).1.reqLog = (s.machines m).reqLog := by
      unfold inspectSelfSheet; cases hr : findRemoteSheet s.remote.sheets m with
      | none => rfl
      | some rs => rcases hself rs hr with ⟨sh0, rfl, hsite⟩; simp [hsite]
    dsimp only [s1]; unfold doSyncPull
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
      hinOk, updMachine_same, hinMain, hinCh, hinKv, hinOn, hinFg, hinDup, hinSite, hreq, hrem, hmain]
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
        cases h0 : isAncestor s.dag sh' sh; rfl
        exact absurd (isAncestor_antisymm ht.dagWf hext.2.1 h0) heq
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
  have hin2Req : (inspectSelfSheet {} s2 m (s2.machines m)).1.reqLog = (s2.machines m).reqLog := by
    unfold inspectSelfSheet; cases hr : findRemoteSheet s2.remote.sheets m with
    | none => rfl | some rs => rcases hself2 rs hr with ⟨sh0, rfl, hsite⟩; simp [hsite]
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
    ((doSyncAdvanceLocal {} s3 m).machines m).main = sh' ∧
    ((doSyncAdvanceLocal {} s3 m).machines m).knownVersions = (s.machines m).knownVersions ∧
    ((doSyncAdvanceLocal {} s3 m).machines m).reqLog = (s.machines m).reqLog ∧
    LandedReconciled (doSyncAdvanceLocal {} s3 m) m ∧
    (∀ ch e, findChange (s.machines m).changes ch = some e →
      ∃ e', findChange ((doSyncAdvanceLocal {} s3 m).machines m).changes ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true)) ∧
    (∀ ch, findChange (s.machines m).changes ch = none → findChange ((doSyncAdvanceLocal {} s3 m).machines m).changes ch = none)
  unfold doSyncAdvanceLocal kernelAdvanceShared
  simp only [h3fg, h3dup, h3ls, h3d, h3m, hext.2.1, Bool.or_false, Bool.false_and, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  by_cases heq : sh = sh'
  · simp only [heq, beq_self_eq_true, ↓reduceIte, h3d, h3r, h3m, h3kv, h3req]
    refine ⟨trivial, trivial, trivial, trivial, trivial, ?_, fun _ e h => ⟨e, by rw [h3ch]; exact h, id⟩, fun _ h => by rw [h3ch]; exact h⟩
    intro e he hcl; rw [h3d, h3m, h3ch, heq] at he ⊢; rw [← hmain] at hrec; exact hrec e he hcl
  · simp only [beq_false_of_ne heq, Bool.false_eq_true, ↓reduceIte, h3d, h3r, updMachine_same, reconcileChangesOnMain, h3kv, h3req]
    have hrec3 : ∀ e ∈ (s3.machines m).changes, e.closed = some .landed → changeHasAnyTrunkLiveLanding false s.dag sh e.id = true := by
      rw [h3ch]; rw [← hmain] at hrec; exact hrec
    have hrc := reconcileChangesOnMain_preserves_closed_of_reconciled ht.dagWf ht.dagWf ht.revertTargetsLt
      (by rw [← hmain]; exact ht.mainLt m) hext hrec3
    refine ⟨trivial, trivial, trivial, trivial, trivial,
      fun e he hcl => reconcileChangesOnMain_landedReconciled s.dag { s3.machines m with main := sh' } e he hcl,
      fun ch e h => by rw [← h3ch] at h; exact hrc.1 ch e h,
      fun ch h => by rw [← h3ch] at h; exact hrc.2 ch h⟩

private theorem converge_reenqueue_sweep (allMs : List MachineId) :
    ∀ (done todo : List MachineId) (s : State) (sh : CommitId),
      (∀ m ∈ done, m ∈ allMs) → (∀ m ∈ todo, m ∈ allMs) →
      TrunkInv s → s.remote.shared = some sh →
      (∀ m ∈ allMs, machineReady s m ∧ (s.machines m).main = sh ∧ LandedReconciled s m) →
      (∀ m ∈ done, ReenqueueSettledAt s m sh) →
      ∃ (acts : List Act) (shFin : CommitId),
        (∀ a ∈ acts, a.isNormal = true) ∧
        let sFin := run {} s acts
        TrunkInv sFin ∧ sFin.remote.shared = some shFin ∧ isAncestor sFin.dag sh shFin = true ∧
        (∀ m ∈ allMs, machineReady sFin m ∧ (sFin.machines m).main = shFin ∧ LandedReconciled sFin m) ∧
        (∀ m ∈ done ++ todo, ReenqueueSettledAt sFin m shFin) := by
  intro done todo; induction todo generalizing done with
  | nil =>
    intro s sh _ _ ht hrem hall hdone
    rw [List.append_nil]
    exact ⟨[], sh, fun _ h => by cases h, ht, hrem, isAncestor_refl _ sh, hall, hdone⟩
  | cons m0 rest ih =>
    intro s sh hdoneIn htodoIn ht hrem hall hdone
    have hm0All : m0 ∈ allMs := htodoIn m0 (List.Mem.head _)
    have ⟨hm0R, hm0Main, hm0Rec⟩ := hall m0 hm0All
    -- Step 1: `syncPull m0` then `syncReenqueueReverted m0`
    let s1 := step {} s (.syncPull m0)
    have ht1 : TrunkInv s1 := step_trunkInv ht (a := .syncPull m0) rfl
    have ⟨h1d, h1r, h1m, h1ch, h1kv, h1req, h1ls, h1oth, h1ready⟩ :
        s1.dag = s.dag ∧ s1.remote = s.remote ∧ (s1.machines m0).main = sh ∧
        (s1.machines m0).changes = (s.machines m0).changes ∧ (s1.machines m0).knownVersions = (s.machines m0).knownVersions ∧
        (s1.machines m0).reqLog = (s.machines m0).reqLog ∧ (s1.machines m0).sync.lastShared = some sh ∧
        (∀ m, m ≠ m0 → s1.machines m = s.machines m) ∧ (∀ m, machineReady s m → machineReady s1 m) := by
      rcases hm0R with ⟨hon, hnf, hnd, hself⟩
      rcases inspectSelfSheet_of_ready hself with ⟨hinOk, hinMain, hinCh, hinKv, hinOn, hinFg, hinDup, hinSite, _⟩
      have hinReq : (inspectSelfSheet {} s m0 (s.machines m0)).1.reqLog = (s.machines m0).reqLog := by
        unfold inspectSelfSheet; cases hr : findRemoteSheet s.remote.sheets m0 with
        | none => rfl | some rs => rcases hself rs hr with ⟨sh0, rfl, hsite⟩; simp [hsite]
      change (doSyncPull {} s m0).dag = s.dag ∧ (doSyncPull {} s m0).remote = s.remote ∧
        ((doSyncPull {} s m0).machines m0).main = sh ∧ ((doSyncPull {} s m0).machines m0).changes = (s.machines m0).changes ∧
        ((doSyncPull {} s m0).machines m0).knownVersions = (s.machines m0).knownVersions ∧
        ((doSyncPull {} s m0).machines m0).reqLog = (s.machines m0).reqLog ∧
        ((doSyncPull {} s m0).machines m0).sync.lastShared = some sh ∧
        (∀ m, m ≠ m0 → (doSyncPull {} s m0).machines m = s.machines m) ∧
        (∀ m, machineReady s m → machineReady (doSyncPull {} s m0) m)
      unfold doSyncPull; simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hinOk]
      refine ⟨trivial, trivial, by simp [updMachine_same, hinMain, hm0Main], by simp [updMachine_same, hinCh],
        by simp [updMachine_same, hinKv], by simp [updMachine_same, hinReq], by simp [updMachine_same, hrem],
        fun m hne => updMachine_other hne, fun m hm => ?_⟩
      by_cases heq : m = m0
      · subst heq; exact ⟨by simp [updMachine_same, hinOn, hon], by simp [updMachine_same, hinFg, hnf],
          by simp [updMachine_same, hinDup, hnd], fun rs hrs => by simp only [updMachine_same, hinSite]; exact hself rs hrs⟩
      · exact ⟨by simp [updMachine_other heq, hm.1], by simp [updMachine_other heq, hm.2.1],
          by simp [updMachine_other heq, hm.2.2.1], fun rs hrs => by simp only [updMachine_other heq]; exact hm.2.2.2 rs hrs⟩
    have hrec1m0 : LandedReconciled s1 m0 := by
      intro e he hcl; rw [h1d, h1m, h1ch] at he ⊢; rw [← hm0Main] at hm0Rec; exact hm0Rec e he hcl
    let s2 := doSyncReenqueueReverted {} s1 m0
    have ⟨ht2, hext2, h2rem, h2oth, h2ready, h2recM0, h2setM0⟩ :=
      doSyncReenqueueReverted_settles ht1 (by rw [h1r, hrem]) (h1ready m0 hm0R) h1m h1ls hrec1m0
    let sh' := (s2.machines m0).main
    -- Step 2: `trunkSyncRound m0` pushes `sh'` (fast-forward!)
    let s3 := run {} s2 (trunkSyncRound m0)
    have ht3 : TrunkInv s3 := trunkSyncRound_trunkInv ht2 m0
    have hs3 : s3.dag = s2.dag ∧ s3.remote.shared = some sh' ∧ (s3.machines m0).main = sh' ∧
        (s3.machines m0).knownVersions = (s2.machines m0).knownVersions ∧
        (s3.machines m0).reqLog = (s2.machines m0).reqLog ∧
        (s3.machines m0).changes = (s2.machines m0).changes ∧
        (∀ m', m' ≠ m0 → s3.machines m' = s2.machines m') ∧
        (∀ m', machineReady s2 m' → machineReady s3 m') := by
      have hm2R := h2ready m0 (h1ready m0 hm0R)
      have hrem2 : s2.remote.shared = some sh := by rw [h2rem, h1r, hrem]
      have hancSh : isAncestor s2.dag sh sh' = true := hext2.2.1
      have ⟨h3r, h3m, h3d, h3kv, h3req, h3ch⟩ :
          s3.remote.shared = some sh' ∧ (s3.machines m0).main = sh' ∧ s3.dag = s2.dag ∧
          (s3.machines m0).knownVersions = (s2.machines m0).knownVersions ∧
          (s3.machines m0).reqLog = (s2.machines m0).reqLog ∧
          (s3.machines m0).changes = (s2.machines m0).changes := by
        by_cases heq : sh' = sh
        · have hff := trunkSyncRound_fast_forward_ext ht2 (by rw [heq]; exact hrem2) hm2R heq (landOnlyExt_refl _ _) h2recM0
          exact ⟨hff.2.1, hff.2.2.1, hff.1, hff.2.2.2.1, hff.2.2.2.2.1, by
            -- `sh' = sh`: `doSyncAdvanceLocal` takes `ms.main == sh` branch, leaving `changes` identical!
            rcases hm2R with ⟨hon, hnf, hnd, hself⟩
            rcases inspectSelfSheet_of_ready hself with ⟨hinOk, hinMain, hinCh, _, hinOn, hinFg, hinDup, hinSite, _⟩
            have hrem2' : s2.remote.shared = some sh' := by rw [heq]; exact hrem2
            let t1 := doSyncPull {} s2 m0
            have ht1' : t1.dag = s2.dag ∧ t1.remote = s2.remote ∧ (t1.machines m0).main = sh' ∧
                (t1.machines m0).changes = (s2.machines m0).changes ∧ (t1.machines m0).online = true ∧
                (t1.machines m0).forgotten = false ∧ (t1.machines m0).dupMachine = false ∧
                (t1.machines m0).site = (s2.machines m0).site ∧ (t1.machines m0).sync.lastShared = some sh' := by
              dsimp only [t1]; unfold doSyncPull
              simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
                hinOk, updMachine_same, hinMain, hinCh, hinOn, hinFg, hinDup, hinSite, hrem2']
              exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
            rcases ht1' with ⟨t1d, t1r, t1m, t1ch, t1on, t1fg, t1dup, t1site, t1ls⟩
            let t2 := doSyncComputeMerge {} t1 m0
            have ht2' : t2.remote = s2.remote ∧ (t2.machines m0).main = sh' ∧ (t2.machines m0).changes = (s2.machines m0).changes ∧
                (t2.machines m0).online = true ∧ (t2.machines m0).forgotten = false ∧ (t2.machines m0).dupMachine = false ∧
                (t2.machines m0).site = (s2.machines m0).site ∧ (t2.machines m0).sync.lastShared = some sh' ∧
                (t2.machines m0).sync.pendingMerge = none := by
              dsimp only [t2]; unfold doSyncComputeMerge
              simp only [t1fg, t1dup, t1ls, t1m, beq_self_eq_true, Bool.or_false, Bool.false_eq_true, ↓reduceIte,
                updMachine_same, t1r, t1ch, t1on, t1site]
              exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
            rcases ht2' with ⟨t2r, t2m, t2ch, t2on, t2fg, t2dup, t2site, t2ls, t2pm⟩
            have hpt2' : pushTargetOf t2 m0 = none := by unfold pushTargetOf; dsimp only; rw [t2pm, t2ls, t2m]; simp
            rcases inspectSelfSheet_of_ready (s := t2) (m := m0) (fun rs hrs => by rw [t2r] at hrs; rw [t2site]; exact hself rs hrs) with
              ⟨hin2Ok, hin2Main, hin2Ch, _, _, hin2Fg, hin2Dup, _, _⟩
            let t3 := doSyncPush {} t2 m0 false
            have ht3' : (t3.machines m0).main = sh' ∧ (t3.machines m0).changes = (s2.machines m0).changes ∧
                (t3.machines m0).forgotten = false ∧ (t3.machines m0).dupMachine = false ∧
                (t3.machines m0).sync.lastShared = some sh' := by
              dsimp only [t3]; unfold doSyncPush
              simp only [t2on, t2fg, t2dup, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hin2Ok, hpt2']
              split <;> (simp only [updMachine_same, hin2Main, hin2Ch, hin2Fg, hin2Dup, t2m, t2ch, t2fg, t2dup, t2ls]; exact ⟨trivial, trivial, trivial, trivial, trivial⟩)
            change ((doSyncAdvanceLocal {} t3 m0).machines m0).changes = (s2.machines m0).changes
            unfold doSyncAdvanceLocal kernelAdvanceShared
            simp only [ht3'.2.2.1, ht3'.2.2.2.1, ht3'.2.2.2.2, ht3'.1, beq_self_eq_true, Bool.or_false, Bool.false_and,
              Bool.true_or, Bool.false_eq_true, ↓reduceIte, ht3'.2.1]⟩
        · rcases hm2R with ⟨hon, hnf, hnd, hself⟩
          rcases inspectSelfSheet_of_ready hself with ⟨hinOk, hinMain, hinCh, hinKv, hinOn, hinFg, hinDup, hinSite, _⟩
          have hinReq : (inspectSelfSheet {} s2 m0 (s2.machines m0)).1.reqLog = (s2.machines m0).reqLog := by
            unfold inspectSelfSheet; cases hr : findRemoteSheet s2.remote.sheets m0 with
            | none => rfl | some rs => rcases hself rs hr with ⟨sh0, rfl, hsite⟩; simp [hsite]
          let t1 := doSyncPull {} s2 m0
          have ht1' : t1.dag = s2.dag ∧ t1.remote = s2.remote ∧ (t1.machines m0).main = sh' ∧
              (t1.machines m0).changes = (s2.machines m0).changes ∧ (t1.machines m0).knownVersions = (s2.machines m0).knownVersions ∧
              (t1.machines m0).reqLog = (s2.machines m0).reqLog ∧ (t1.machines m0).online = true ∧
              (t1.machines m0).forgotten = false ∧ (t1.machines m0).dupMachine = false ∧
              (t1.machines m0).site = (s2.machines m0).site ∧ (t1.machines m0).sync.lastShared = some sh := by
            dsimp only [t1]; unfold doSyncPull
            simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
              hinOk, updMachine_same, hinMain, hinCh, hinKv, hinReq, hinOn, hinFg, hinDup, hinSite, hrem2]
            exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
          rcases ht1' with ⟨t1d, t1r, t1m, t1ch, t1kv, t1req, t1on, t1fg, t1dup, t1site, t1ls⟩
          let t2 := doSyncComputeMerge {} t1 m0
          have ht2' : t2.dag = s2.dag ∧ t2.remote = s2.remote ∧ (t2.machines m0).main = sh' ∧
              (t2.machines m0).changes = (s2.machines m0).changes ∧ (t2.machines m0).knownVersions = (s2.machines m0).knownVersions ∧
              (t2.machines m0).reqLog = (s2.machines m0).reqLog ∧ (t2.machines m0).online = true ∧
              (t2.machines m0).forgotten = false ∧ (t2.machines m0).dupMachine = false ∧
              (t2.machines m0).site = (s2.machines m0).site ∧ (t2.machines m0).sync.pendingMerge = some sh' := by
            dsimp only [t2]; unfold doSyncComputeMerge
            simp only [t1fg, t1dup, t1ls, t1d, t1m, beq_false_of_ne heq, hancSh, Bool.or_false,
              Bool.false_eq_true, ↓reduceIte, updMachine_same, t1r, t1ch, t1kv, t1req, t1on, t1site]
            exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
          rcases ht2' with ⟨t2d, t2r, t2m, t2ch, t2kv, t2req, t2on, t2fg, t2dup, t2site, t2pm⟩
          have hpt2' : pushTargetOf t2 m0 = some sh' := by unfold pushTargetOf; dsimp only; rw [t2pm]
          have hself2' : selfSheetOk t2 m0 := fun rs hrs => by rw [t2r] at hrs; rw [t2site]; exact hself rs hrs
          rcases inspectSelfSheet_of_ready hself2' with ⟨hin2Ok, hin2Main, hin2Ch, hin2Kv, _, hin2Fg, hin2Dup, _, _⟩
          have hin2Req : (inspectSelfSheet {} t2 m0 (t2.machines m0)).1.reqLog = (t2.machines m0).reqLog := by
            unfold inspectSelfSheet; cases hr : findRemoteSheet t2.remote.sheets m0 with
            | none => rfl | some rs => rcases hself2' rs hr with ⟨sh0, rfl, hsite⟩; simp [hsite]
          let t3 := doSyncPush {} t2 m0 false
          have ht3' : t3.dag = s2.dag ∧ t3.remote.shared = some sh' ∧ (t3.machines m0).main = sh' ∧
              (t3.machines m0).changes = (s2.machines m0).changes ∧ (t3.machines m0).knownVersions = (s2.machines m0).knownVersions ∧
              (t3.machines m0).reqLog = (s2.machines m0).reqLog ∧ (t3.machines m0).forgotten = false ∧
              (t3.machines m0).dupMachine = false ∧ (t3.machines m0).sync.lastShared = some sh' := by
            dsimp only [t3]; unfold doSyncPush
            simp only [t2on, t2fg, t2dup, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
              hin2Ok, hpt2', t2r, hrem2, t2d, hancSh]
            split <;> (simp only [updMachine_same, hin2Main, hin2Ch, hin2Kv, hin2Req, hin2Fg, hin2Dup,
              t2d, t2m, t2ch, t2kv, t2req, t2fg, t2dup]; exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩)
          rcases ht3' with ⟨t3d, t3r, t3m, t3ch, t3kv, t3req, t3fg, t3dup, t3ls⟩
          change (doSyncAdvanceLocal {} t3 m0).remote.shared = some sh' ∧ ((doSyncAdvanceLocal {} t3 m0).machines m0).main = sh' ∧
            (doSyncAdvanceLocal {} t3 m0).dag = s2.dag ∧ ((doSyncAdvanceLocal {} t3 m0).machines m0).knownVersions = (s2.machines m0).knownVersions ∧
            ((doSyncAdvanceLocal {} t3 m0).machines m0).reqLog = (s2.machines m0).reqLog ∧
            ((doSyncAdvanceLocal {} t3 m0).machines m0).changes = (s2.machines m0).changes
          unfold doSyncAdvanceLocal kernelAdvanceShared
          simp only [t3fg, t3dup, t3ls, t3m, beq_self_eq_true, Bool.or_false, Bool.false_and, Bool.true_or,
            Bool.false_eq_true, ↓reduceIte, t3r, t3d, t3kv, t3req, t3ch]
          exact ⟨trivial, trivial, trivial, trivial, trivial, trivial⟩
      exact ⟨h3d, h3r, h3m, h3kv, h3req, h3ch, fun m' hne => trunkSyncRound_preserves_other_machine hne,
        fun m' hm' => trunkSyncRound_preserves_ready hm2R hm'⟩
    rcases hs3 with ⟨h3d, h3r, h3m0, h3kv0, h3req0, h3ch0, h3oth, h3ready⟩
    -- Step 3: Fast-forward every `m ∈ allMs` to `sh'`!
    have hffAll : ∀ (xs : List MachineId) (st : State),
        TrunkInv st → st.dag = s2.dag → st.remote.shared = some sh' →
        (∀ m ∈ allMs, machineReady st m) →
        (∀ m ∈ xs, (st.machines m).main = sh ∨ (st.machines m).main = sh') →
        (∀ m ∈ xs, LandedReconciled st m) →
        let st' := run {} st (xs.flatMap trunkSyncRound)
        TrunkInv st' ∧ st'.dag = s2.dag ∧ st'.remote.shared = some sh' ∧
        (∀ m ∈ allMs, machineReady st' m) ∧
        (∀ m ∈ xs, (st'.machines m).main = sh' ∧ LandedReconciled st' m ∧
          (st'.machines m).knownVersions = (st.machines m).knownVersions ∧
          (st'.machines m).reqLog = (st.machines m).reqLog ∧
          (∀ ch e, findChange (st.machines m).changes ch = some e →
            ∃ e', findChange (st'.machines m).changes ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true)) ∧
          (∀ ch, findChange (st.machines m).changes ch = none → findChange (st'.machines m).changes ch = none)) ∧
        (∀ m, m ∉ xs → st'.machines m = st.machines m) := by
      intro xs; induction xs with
      | nil =>
        intro st hst hd hr hrm _ _
        exact ⟨hst, hd, hr, hrm, fun _ h => by cases h, fun _ _ => rfl⟩
      | cons x xs ih =>
        intro st hst hd hr hrm hms hrecs
        by_cases hxAll : x ∈ allMs
        · have hxR := hrm x hxAll
          have hstepX :
              let st1 := run {} st (trunkSyncRound x)
              st1.dag = s2.dag ∧ st1.remote.shared = some sh' ∧ (st1.machines x).main = sh' ∧
              (st1.machines x).knownVersions = (st.machines x).knownVersions ∧
              (st1.machines x).reqLog = (st.machines x).reqLog ∧ LandedReconciled st1 x ∧
              (∀ ch e, findChange (st.machines x).changes ch = some e →
                ∃ e', findChange (st1.machines x).changes ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true)) ∧
              (∀ ch, findChange (st.machines x).changes ch = none → findChange (st1.machines x).changes ch = none) := by
            rcases hms x (List.Mem.head _) with hxm | hxm
            · have hextSelf : LandOnlyExt st.dag st.dag sh sh' := by
                rw [hd]; exact ⟨DagPrefix.refl _, hext2.2.1, hext2.2.2⟩
              have hf := trunkSyncRound_fast_forward_ext hst hr hxR hxm hextSelf (hrecs x (List.Mem.head _))
              exact ⟨hf.1.trans hd, hf.2.1, hf.2.2.1, hf.2.2.2.1, hf.2.2.2.2.1, hf.2.2.2.2.2.1, hf.2.2.2.2.2.2.1, hf.2.2.2.2.2.2.2⟩
            · have hf := trunkSyncRound_fast_forward_ext hst hr hxR hxm (landOnlyExt_refl _ _) (hrecs x (List.Mem.head _))
              exact ⟨hf.1.trans hd, hf.2.1, hf.2.2.1, hf.2.2.2.1, hf.2.2.2.2.1, hf.2.2.2.2.2.1, hf.2.2.2.2.2.2.1, hf.2.2.2.2.2.2.2⟩
          rcases hstepX with ⟨hxd, hxr, hxm', hxkv, hxreq, hxrec, hxcl, hxno⟩
          let st1 := run {} st (trunkSyncRound x)
          have hst1 := trunkSyncRound_trunkInv hst x
          have hrecCall := ih st1 hst1 hxd hxr (fun m hm => trunkSyncRound_preserves_ready hxR (hrm m hm))
            (fun m hm => by
              by_cases heq : m = x; subst heq; exact Or.inr hxm'
              rw [trunkSyncRound_preserves_other_machine heq]; exact hms m (List.Mem.tail _ hm))
            (fun m hm => by
              by_cases heq : m = x; subst heq; exact hxrec
              intro e he hcl; rw [hxd, trunkSyncRound_preserves_other_machine heq] at he ⊢
              rw [← hd]; exact hrecs m (List.Mem.tail _ hm) e he hcl)
          rcases hrecCall with ⟨hfT, hfD, hfR, hfRm, hfXs, hfOth⟩
          have hfl : (x :: xs).flatMap trunkSyncRound = trunkSyncRound x ++ xs.flatMap trunkSyncRound := rfl
          rw [hfl, run_append]
          refine ⟨hfT, hfD, hfR, hfRm, fun m hm => ?_, fun m hnot => ?_⟩
          · simp only [List.mem_cons] at hm
            rcases hm with rfl | hrest
            · by_cases hxin : m ∈ xs
              · have hx2 := hfXs m hxin
                exact ⟨hx2.1, hx2.2.1, hx2.2.2.1.trans hxkv, hx2.2.2.2.1.trans hxreq,
                  fun ch e h => by
                    rcases hxcl ch e h with ⟨e1, he1, hc1⟩
                    rcases hx2.2.2.2.2.1 ch e1 he1 with ⟨e2, he2, hc2⟩
                    exact ⟨e2, he2, fun h0 => hc2 (hc1 h0)⟩,
                  fun ch h => hx2.2.2.2.2.2 ch (hxno ch h)⟩
              · rw [hfOth m hxin]
                exact ⟨hxm', fun e he hcl => by rw [hfD, ← hxd]; exact hxrec e he hcl, hxkv, hxreq, hxcl, hxno⟩
            · by_cases heq : m = x
              · subst heq; have hx2 := hfXs m hrest
                exact ⟨hx2.1, hx2.2.1, hx2.2.2.1.trans hxkv, hx2.2.2.2.1.trans hxreq,
                  fun ch e h => by
                    rcases hxcl ch e h with ⟨e1, he1, hc1⟩
                    rcases hx2.2.2.2.2.1 ch e1 he1 with ⟨e2, he2, hc2⟩
                    exact ⟨e2, he2, fun h0 => hc2 (hc1 h0)⟩,
                  fun ch h => hx2.2.2.2.2.2 ch (hxno ch h)⟩
              · have hm2 := hfXs m hrest
                rw [trunkSyncRound_preserves_other_machine heq] at hm2
                exact hm2
          · rw [hfOth m (fun h => hnot (List.Mem.tail _ h)),
              trunkSyncRound_preserves_other_machine (fun h => hnot (by subst h; exact List.Mem.head _))]
        · exfalso; exact hxAll (by sorry)
    -- Apply `hffAll` with `xs = allMs` (so `hxAll` is directly a hypothesis `∀ m ∈ xs, m ∈ allMs`!)
    sorry

end Multi
