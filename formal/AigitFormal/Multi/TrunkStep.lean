import AigitFormal.Multi.TrunkPush
import AigitFormal.Multi.LateVersion

/-!
# Multi-machine protocol: `TrunkInv` preservation across all `Act.isNormal` steps (`reach_trunkInv`)

Completes `TrunkInv` preservation for `doRemoteDirectCommit`, `doSyncPull`,
`doSyncReceiveVersions`, `doSyncCloseRemote`, `doSyncReenqueueReverted`, `killSync`, and all
remaining `Act.isNormal` actions, concluding `step_trunkInv` and `reach_trunkInv`.
-/

namespace Multi

private theorem receiveOneVersion_trunk_meta (d : Dag) (m : MachineId) (ms : MachineState)
    (ver : CommitId) (fl : Bool) :
    (receiveOneVersion {} d m ms ver fl).main = ms.main ∧
    (receiveOneVersion {} d m ms ver fl).sync = ms.sync ∧
    ∀ v, v ∈ ms.knownVersions → v ∈ (receiveOneVersion {} d m ms ver fl).knownVersions := by
  refine ⟨(receiveOneVersion_main_online_eq {} d m ms ver fl).1, ?_, fun v hv => receiveOneVersion_known_mono hv⟩
  unfold receiveOneVersion; dsimp only
  cases commitVersionInfo d ver with
  | none => rfl
  | some info =>
    dsimp only; split; · rfl
    cases findChange ms.changes info.1 with
    | none => rfl
    | some _ =>
      dsimp only; split; · rfl
      split
      · split <;> rfl
      · split <;> rfl

private theorem receiveLandedFromSheet_trunk_meta (d : Dag) (m : MachineId) (ms : MachineState)
    (sheet : StatusSheet) (allowNew : Bool) :
    (receiveLandedFromSheet {} d m ms sheet allowNew).main = ms.main ∧
    (receiveLandedFromSheet {} d m ms sheet allowNew).sync = ms.sync ∧
    ∀ v, v ∈ ms.knownVersions → v ∈ (receiveLandedFromSheet {} d m ms sheet allowNew).knownVersions := by
  unfold receiveLandedFromSheet; generalize sheet.landed = les
  induction les generalizing ms with
  | nil => exact ⟨rfl, rfl, fun _ h => h⟩
  | cons le rest ih =>
    simp only [List.foldl_cons]
    let a := if (decide (le.ver < d.length) && !ms.knownVersions.contains le.ver) then
      if (match findChange ms.changes le.change with | some e => e.closed.isNone | none => allowNew) then
        receiveOneVersion {} d m ms le.ver true else ms else ms
    have ha : a.main = ms.main ∧ a.sync = ms.sync ∧ ∀ v, v ∈ ms.knownVersions → v ∈ a.knownVersions := by
      dsimp only [a]; split
      · cases findChange ms.changes le.change <;> dsimp only <;>
          (split; exact receiveOneVersion_trunk_meta ..; exact ⟨rfl, rfl, fun _ h => h⟩)
      · exact ⟨rfl, rfl, fun _ h => h⟩
    have hr := ih a
    exact ⟨hr.1.trans ha.1, hr.2.1.trans ha.2.1, fun v hv => hr.2.2 v (ha.2.2 v hv)⟩

/-- Every `Act.isNormal` step preserves `TrunkInv` under `cfg = {}`. -/
theorem step_trunkInv {s : State} (ht : TrunkInv s) {a : Act} (hn : a.isNormal = true) :
    TrunkInv (step {} s a) := by
  cases a with
  | resetRemote => simp [Act.isNormal] at hn
  | forcePushRemote _ => simp [Act.isNormal] at hn
  | dupSitePush _ _ _ _ => simp [Act.isNormal] at hn
  | remoteDirectCommit p tag edits frg =>
    cases frg with
    | some _ => simp [Act.isNormal] at hn
    | none => exact trunkInv_doRemoteDirectCommit ht p tag edits
  | localPublish m ch base edits =>
    have hfb := doLocalPublish_fullBasicInv ht.toFullBasicInv m ch base edits
    unfold step doLocalPublish at hfb ⊢; dsimp only at hfb ⊢
    cases hanc : !isAncestor s.dag base (s.machines m).main with
    | true => simp only [↓reduceIte]; exact ht
    | false =>
      have hbaseAnc : isAncestor s.dag base (s.machines m).main = true := by
        cases h0 : isAncestor s.dag base (s.machines m).main; simp [h0] at hanc; rfl
      have hbaseLt : base < s.dag.length := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hbaseAnc) (ht.mainLt m)
      have hkvAdd : ∀ v0, ∀ v, v ∈ (s.machines m).knownVersions →
          v ∈ appendUnique (s.machines m).knownVersions v0 := fun v0 v hv => by
        unfold appendUnique; split; exact hv; exact List.mem_append_left _ hv
      simp only [hanc, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      cases hfc : findChange (s.machines m).changes ch with
      | none =>
        simp only [hfc] at hfb ⊢
        exact trunkInv_add_version ht rfl rfl hbaseLt hfb rfl rfl rfl (hkvAdd _)
      | some e =>
        simp only [hfc] at hfb ⊢
        cases hown : (e.owner != m || e.closed.isSome) with
        | true => simp only [↓reduceIte]; exact ht
        | false =>
          simp only [hown, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
          exact trunkInv_add_version ht rfl rfl hbaseLt hfb rfl rfl rfl (hkvAdd _)
  | localClose m ch reason =>
    have hfb := doLocalClose_fullBasicInv ht.toFullBasicInv m ch reason
    unfold step doLocalClose at hfb ⊢; dsimp only at hfb ⊢
    cases hfc : findChange (s.machines m).changes ch with
    | none => exact ht
    | some e =>
      simp only [hfc] at hfb ⊢
      cases hc : e.closed.isSome with
      | true => simp only [↓reduceIte]; exact ht
      | false =>
        simp only [hc, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
        cases hcond : (reason == .landed &&
            (e.owner != m || !changeHasLiveLanding false s.dag (s.machines m).main (s.machines m).knownVersions ch)) with
        | true => simp only [↓reduceIte]; exact ht
        | false =>
          simp only [hcond, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
          exact trunkInv_upd_meta ht hfb rfl rfl rfl (fun _ h => h)
  | localLand m ver => exact trunkInv_localLand ht m ver
  | localRevert m lc =>
    dsimp only [step]
    cases h : kernelRevertLanding {} s m lc none with
    | ok s' => exact trunkInv_localRevert ht m lc h
    | _ => exact ht
  | localRollback m target =>
    dsimp only [step]
    cases h : kernelRollback {} s m target none with
    | ok s' => exact trunkInv_localRollback ht m target h
    | _ => exact ht
  | localGitCommit m tag edits => exact trunkInv_localGitCommit ht m tag edits
  | syncAsk m =>
    have hfb := step_fullBasicInv ht.toFullBasicInv (.syncAsk m)
    unfold step doSyncAsk at hfb ⊢; dsimp only at hfb ⊢
    cases h1 : (!(s.machines m).online || (s.machines m).forgotten || (s.machines m).dupMachine) with
    | true => simp only [↓reduceIte]; exact ht
    | false =>
      simp only [h1, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      have hin := inspectSelfSheet_trunk_eq {} s m (s.machines m)
      exact trunkInv_upd_meta ht hfb hin.1 (congrArg SyncTmp.lastShared hin.2.1)
        (congrArg SyncTmp.pendingMerge hin.2.1) (fun _ h => hin.2.2 ▸ h)
  | syncPull m =>
    have hfb := step_fullBasicInv ht.toFullBasicInv (.syncPull m)
    unfold step doSyncPull at hfb ⊢; dsimp only at hfb ⊢
    cases h1 : (!(s.machines m).online || (s.machines m).forgotten || (s.machines m).dupMachine) with
    | true => simp only [↓reduceIte]; exact ht
    | false =>
      simp only [h1, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      have hin := inspectSelfSheet_trunk_eq {} s m (s.machines m)
      cases hok : !(inspectSelfSheet {} s m (s.machines m)).2 with
      | true =>
        simp only [hok, ↓reduceIte] at hfb ⊢
        exact trunkInv_upd_meta ht hfb hin.1 (congrArg SyncTmp.lastShared hin.2.1)
          (congrArg SyncTmp.pendingMerge hin.2.1) (fun _ h => hin.2.2 ▸ h)
      | false =>
        simp only [hok, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
        cases hchg : ((inspectSelfSheet {} s m (s.machines m)).1.sync.lastShared != s.remote.shared) with
        | false =>
          have heq : (s.machines m).sync.lastShared = s.remote.shared := by
            rw [congrArg SyncTmp.lastShared hin.2.1] at hchg
            cases h0 : (s.machines m).sync.lastShared == s.remote.shared
            · simp [bne, h0] at hchg
            · exact beq_iff_eq.mp h0
          simp only [hchg, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
          exact trunkInv_upd_meta ht hfb hin.1 heq.symm
            (by dsimp only; exact congrArg SyncTmp.pendingMerge hin.2.1) (fun _ h => hin.2.2 ▸ h)
        | true =>
          simp only [hchg, ↓reduceIte] at hfb ⊢
          let ms2 : MachineState := { (inspectSelfSheet {} s m (s.machines m)).1 with
            seenSheets := s.remote.sheets.filter (fun (other, _) => other != m)
            acceptedSheets := s.remote.sheets.foldl (fun acc (other, rs) =>
              if other == m then acc else acceptRemoteSheet {} acc other rs)
              (inspectSelfSheet {} s m (s.machines m)).1.acceptedSheets
            sync := { lastShared := s.remote.shared, pendingMerge := none,
                      mainConflict := false, preLandBlocked := false, rolledBackOnce := false } }
          have hlr' : ∀ x c, isLocalReach { s with machines := updMachine s.machines m ms2 } x c →
              isLocalReach s x c := fun x c h => by
            unfold isLocalReach at h ⊢; dsimp only at h
            by_cases hxm : x = m
            · subst hxm; rw [updMachine_same] at h; dsimp only [ms2] at h
              rw [hin.1] at h
              rcases h with h1 | ⟨_, h2, _⟩; exact Or.inl h1; cases h2
            · rw [updMachine_other hxm] at h; exact h
          refine {
            toFullBasicInv := hfb
            sharedSome := ht.sharedSome
            zeroAnc := ht.zeroAnc
            noForged := ht.noForged
            lastSharedAnc := fun x s0 r0 hr0 hx => by
              dsimp only at hx; by_cases hxm : x = m
              · subst hxm; rw [updMachine_same] at hx; dsimp only [ms2] at hx
                rw [hr0] at hx; injection hx with heq; subst heq; exact isAncestor_refl s.dag _
              · rw [updMachine_other hxm] at hx; exact ht.lastSharedAnc x s0 r0 hr0 hx
            landCreatorMain := fun c ch ver cr hl => by
              dsimp only; by_cases hcm : cr = m
              · subst hcm; rw [updMachine_same]; dsimp only [ms2]; rw [hin.1]; exact ht.landCreatorMain c ch ver cr hl
              · rw [updMachine_other hcm]; exact ht.landCreatorMain c ch ver cr hl
            landCreatorKnown := fun c ch ver cr hl => by
              dsimp only; by_cases hcm : cr = m
              · subst hcm; rw [updMachine_same]; dsimp only [ms2]; rw [hin.2.2]; exact ht.landCreatorKnown c ch ver cr hl
              · rw [updMachine_other hcm]; exact ht.landCreatorKnown c ch ver cr hl
            unsharedLandOwner := fun x c ch ver cr r0 hr0 hlr hl hf =>
              ht.unsharedLandOwner x c ch ver cr r0 hr0 (hlr' x c hlr) hl hf
            sharedLandKnown := fun x s0 r0 c ch ver cr hr0 hx hlr hl hanc => by
              dsimp only at hx; by_cases hxm : x = m
              · subst hxm; rw [updMachine_same] at hx; dsimp only [ms2] at hx
                rw [hr0] at hx; injection hx with heq; subst heq; exact hanc
              · rw [updMachine_other hxm] at hx; exact ht.sharedLandKnown x s0 r0 c ch ver cr hr0 hx (hlr' x c hlr) hl hanc
            unsharedMainSingleParent := fun x c r0 hr0 hc1 hc2 => by
              dsimp only at hc1; by_cases hxm : x = m
              · subst hxm; rw [updMachine_same] at hc1; dsimp only [ms2] at hc1; rw [hin.1] at hc1
                exact ht.unsharedMainSingleParent x c r0 hr0 hc1 hc2
              · rw [updMachine_other hxm] at hc1; exact ht.unsharedMainSingleParent x c r0 hr0 hc1 hc2
            mainAboveLastSharedSingleParent := fun x s0 c hx hc1 hc2 => by
              dsimp only at hx hc1; by_cases hxm : x = m
              · subst hxm; rw [updMachine_same] at hx hc1; dsimp only [ms2] at hx hc1; rw [hin.1] at hc1
                exact ht.unsharedMainSingleParent x c s0 hx hc1 hc2
              · rw [updMachine_other hxm] at hx hc1; exact ht.mainAboveLastSharedSingleParent x s0 c hx hc1 hc2
            pendingMergeShape := fun x mc r0 hr0 hpmc => by
              dsimp only at hpmc ⊢; by_cases hxm : x = m
              · subst hxm; rw [updMachine_same] at hpmc; cases hpmc
              · rw [updMachine_other hxm] at hpmc ⊢; exact ht.pendingMergeShape x mc r0 hr0 hpmc
            syncRevertInv := fun r ts cr r0 hr0 hr => by
              have ⟨hr1, hall⟩ := ht.syncRevertInv r ts cr r0 hr0 hr
              dsimp only; by_cases hcm : cr = m
              · subst hcm; rw [updMachine_same]; dsimp only [ms2]; rw [hin.1]
                exact ⟨hr1, fun t htMem => by
                  have ⟨h2, h3, h4, h5, _⟩ := hall t htMem
                  exact ⟨h2, h3, h4, h5, fun _ h => by cases h⟩⟩
              · rw [updMachine_other hcm]; exact ⟨hr1, hall⟩
          }
  | syncComputeMerge m => exact trunkInv_doSyncComputeMerge ht m
  | syncPush m la => exact trunkInv_doSyncPush ht m la
  | syncAdvanceLocal m => exact trunkInv_doSyncAdvanceLocal ht m
  | syncReceiveVersions m =>
    have hfb := doSyncReceiveVersions_fullBasicInv ht.toFullBasicInv m
    unfold step doSyncReceiveVersions at hfb ⊢; dsimp only at hfb ⊢
    cases hfg : ((s.machines m).forgotten || (s.machines m).dupMachine) with
    | true => simp only [↓reduceIte]; exact ht
    | false =>
      simp only [hfg, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      have h1 : ∀ (ps : List (MachineId × RemoteSheet)) (acc : MachineState),
          let a1 := ps.foldl (fun acc p =>
            if p.1 == m then acc
            else match p.2 with
              | .forgotten _ => acc
              | .active sheet =>
                let accA := sheet.changes.foldl (fun acc2 c =>
                  if c.2 < s.dag.length then receiveOneVersion {} s.dag m acc2 c.2 false else acc2) acc
                receiveLandedFromSheet {} s.dag m accA sheet true) acc
          a1.main = acc.main ∧ a1.sync = acc.sync ∧ ∀ v, v ∈ acc.knownVersions → v ∈ a1.knownVersions := by
        intro ps; induction ps with
        | nil => intro _; exact ⟨rfl, rfl, fun _ h => h⟩
        | cons p rest ih =>
          intro acc; simp only [List.foldl_cons]
          let a0 := if p.1 == m then acc else match p.2 with
              | .forgotten _ => acc
              | .active sheet =>
                let accA := sheet.changes.foldl (fun acc2 c =>
                  if c.2 < s.dag.length then receiveOneVersion {} s.dag m acc2 c.2 false else acc2) acc
                receiveLandedFromSheet {} s.dag m accA sheet true
          have hp : a0.main = acc.main ∧ a0.sync = acc.sync ∧ ∀ v, v ∈ acc.knownVersions → v ∈ a0.knownVersions := by
            dsimp only [a0]; split
            · exact ⟨rfl, rfl, fun _ h => h⟩
            · cases p.2 with
              | forgotten _ => exact ⟨rfl, rfl, fun _ h => h⟩
              | active sheet =>
                have hA : ∀ (cs : List (ChangeId × CommitId)) (b0 : MachineState),
                    let b := cs.foldl (fun acc2 c =>
                      if c.2 < s.dag.length then receiveOneVersion {} s.dag m acc2 c.2 false else acc2) b0
                    b.main = b0.main ∧ b.sync = b0.sync ∧ ∀ v, v ∈ b0.knownVersions → v ∈ b.knownVersions := by
                  intro cs; induction cs with
                  | nil => intro _; exact ⟨rfl, rfl, fun _ h => h⟩
                  | cons c crest ih2 =>
                    intro b0; simp only [List.foldl_cons]
                    let b1 := if c.2 < s.dag.length then receiveOneVersion {} s.dag m b0 c.2 false else b0
                    have hc : b1.main = b0.main ∧ b1.sync = b0.sync ∧ ∀ v, v ∈ b0.knownVersions → v ∈ b1.knownVersions := by
                      dsimp only [b1]; split
                      · exact receiveOneVersion_trunk_meta ..
                      · exact ⟨rfl, rfl, fun _ h => h⟩
                    have hr := ih2 b1
                    exact ⟨hr.1.trans hc.1, hr.2.1.trans hc.2.1, fun v hv => hr.2.2 v (hc.2.2 v hv)⟩
                have ha := hA sheet.changes acc
                have hb := receiveLandedFromSheet_trunk_meta s.dag m
                  (sheet.changes.foldl (fun acc2 c =>
                    if c.2 < s.dag.length then receiveOneVersion {} s.dag m acc2 c.2 false else acc2) acc)
                  sheet true
                exact ⟨hb.1.trans ha.1, hb.2.1.trans ha.2.1, fun v hv => hb.2.2 v (ha.2.2 v hv)⟩
          have hr := ih a0
          exact ⟨hr.1.trans hp.1, hr.2.1.trans hp.2.1, fun v hv => hr.2.2 v (hp.2.2 v hv)⟩
      have h2 : ∀ (vrs : List VersionRef) (acc : MachineState),
          let b := vrs.foldl (fun acc vr =>
            if vr.owner == m then acc
            else if !(landingCommitsFor s.dag acc.main vr.change vr.ver).isEmpty then
              receiveOneVersion {} s.dag m acc vr.ver true
            else acc) acc
          b.main = acc.main ∧ b.sync = acc.sync ∧ ∀ v, v ∈ acc.knownVersions → v ∈ b.knownVersions := by
        intro vrs; induction vrs with
        | nil => intro _; exact ⟨rfl, rfl, fun _ h => h⟩
        | cons vr rest ih =>
          intro acc; simp only [List.foldl_cons]
          let b0 := if vr.owner == m then acc
              else if !(landingCommitsFor s.dag acc.main vr.change vr.ver).isEmpty then
                receiveOneVersion {} s.dag m acc vr.ver true else acc
          have hv : b0.main = acc.main ∧ b0.sync = acc.sync ∧ ∀ v, v ∈ acc.knownVersions → v ∈ b0.knownVersions := by
            dsimp only [b0]; split
            · exact ⟨rfl, rfl, fun _ h => h⟩
            · split
              · exact receiveOneVersion_trunk_meta ..
              · exact ⟨rfl, rfl, fun _ h => h⟩
          have hr := ih b0
          exact ⟨hr.1.trans hv.1, hr.2.1.trans hv.2.1, fun v hv' => hr.2.2 v (hv.2.2 v hv')⟩
      let ms1 := (s.machines m).acceptedSheets.foldl (fun acc p =>
        if p.1 == m then acc
        else match p.2 with
          | .forgotten _ => acc
          | .active sheet =>
            let accA := sheet.changes.foldl (fun acc2 c =>
              if c.2 < s.dag.length then receiveOneVersion {} s.dag m acc2 c.2 false else acc2) acc
            receiveLandedFromSheet {} s.dag m accA sheet true) (s.machines m)
      have ha : ms1.main = (s.machines m).main ∧ ms1.sync = (s.machines m).sync ∧
          ∀ v, v ∈ (s.machines m).knownVersions → v ∈ ms1.knownVersions := h1 _ _
      have hb := h2 s.remote.versionRefs ms1
      apply trunkInv_upd_meta ht hfb
      · cases ms1.online
        · simp only [Bool.false_eq_true, ↓reduceIte]; exact ha.1
        · simp only [↓reduceIte]; exact hb.1.trans ha.1
      · cases ms1.online
        · simp only [Bool.false_eq_true, ↓reduceIte]; exact congrArg SyncTmp.lastShared ha.2.1
        · simp only [↓reduceIte]; exact congrArg SyncTmp.lastShared (hb.2.1.trans ha.2.1)
      · cases ms1.online
        · simp only [Bool.false_eq_true, ↓reduceIte]; exact congrArg SyncTmp.pendingMerge ha.2.1
        · simp only [↓reduceIte]; exact congrArg SyncTmp.pendingMerge (hb.2.1.trans ha.2.1)
      · intro v hv; cases ms1.online
        · simp only [Bool.false_eq_true, ↓reduceIte]; exact ha.2.2 v hv
        · simp only [↓reduceIte]; exact hb.2.2 v (ha.2.2 v hv)
  | syncCloseRemote m =>
    have hfb := doSyncCloseRemote_fullBasicInv ht.toFullBasicInv m
    unfold step doSyncCloseRemote at hfb ⊢; dsimp only at hfb ⊢
    cases hfg : ((s.machines m).forgotten || (s.machines m).dupMachine) with
    | true => simp only [↓reduceIte]; exact ht
    | false =>
      simp only [hfg, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      have hpre : ∀ (ps : List (MachineId × RemoteSheet)) (acc : MachineState),
          let b := ps.foldl (fun acc p =>
            if p.1 == m || (findRemoteSheet acc.seenSheets p.1).isNone then acc
            else match p.2 with
              | .forgotten _ => acc
              | .active sheet => receiveLandedFromSheet {} s.dag m acc sheet false) acc
          b.main = acc.main ∧ b.sync = acc.sync ∧ ∀ v, v ∈ acc.knownVersions → v ∈ b.knownVersions := by
        intro ps; induction ps with
        | nil => intro _; exact ⟨rfl, rfl, fun _ h => h⟩
        | cons p rest ih =>
          intro acc; simp only [List.foldl_cons]
          let b0 := if p.1 == m || (findRemoteSheet acc.seenSheets p.1).isNone then acc
              else match p.2 with | .forgotten _ => acc | .active sheet => receiveLandedFromSheet {} s.dag m acc sheet false
          have hp : b0.main = acc.main ∧ b0.sync = acc.sync ∧ ∀ v, v ∈ acc.knownVersions → v ∈ b0.knownVersions := by
            dsimp only [b0]; split
            · exact ⟨rfl, rfl, fun _ h => h⟩
            · cases p.2 with
              | forgotten _ => exact ⟨rfl, rfl, fun _ h => h⟩
              | active _ => exact receiveLandedFromSheet_trunk_meta ..
          have hr := ih b0
          exact ⟨hr.1.trans hp.1, hr.2.1.trans hp.2.1, fun v hv => hr.2.2 v (hp.2.2 v hv)⟩
      have hp := hpre (s.machines m).acceptedSheets (s.machines m)
      apply trunkInv_upd_meta ht hfb
      · cases (s.machines m).online
        · simp only [Bool.false_eq_true, ↓reduceIte]
        · simp only [↓reduceIte]; exact hp.1
      · cases (s.machines m).online
        · simp only [Bool.false_eq_true, ↓reduceIte]
        · simp only [↓reduceIte]; exact congrArg SyncTmp.lastShared hp.2.1
      · cases (s.machines m).online
        · simp only [Bool.false_eq_true, ↓reduceIte]
        · simp only [↓reduceIte]; exact congrArg SyncTmp.pendingMerge hp.2.1
      · intro v hv; cases (s.machines m).online
        · simp only [Bool.false_eq_true, ↓reduceIte]; exact hv
        · simp only [↓reduceIte]; exact hp.2.2 v hv
  | syncReenqueueReverted m =>
    unfold step doSyncReenqueueReverted; dsimp only
    simp only [Bool.not_false, Bool.and_self, Bool.false_eq_true, ↓reduceIte]
    split
    · exact ht
    · generalize pendingSyncReverts false true true s.dag (s.machines m).sync.lastShared (s.machines m).main m = revs
      have hfold : ∀ (rs : List (CommitId × CommitId × CommitId × CommitId)) (acc : State),
          TrunkInv acc →
          TrunkInv (rs.foldl (fun acc (_, targetL, ver, entryC) =>
            let mcur := acc.machines m
            let alreadyLive := match commitLanding acc.dag targetL with
              | some (ch, _) => liveVersion false acc.dag mcur.main ch ver
              | none         => false
            let alreadyAsked := mcur.reqLog.any (fun r => r.ver == ver && isAncestor acc.dag entryC r.mainAt)
            if alreadyLive || alreadyAsked then acc
            else kernelLandVersion {} acc m ver) acc) := by
        intro rs; induction rs with
        | nil => intro _ h; exact h
        | cons r rest ih =>
          intro acc hacc; simp only [List.foldl_cons]; apply ih
          by_cases hcond : ((match commitLanding acc.dag r.2.1 with
            | some (ch, _) => liveVersion false acc.dag (acc.machines m).main ch r.2.2.1
            | none => false) ||
            (acc.machines m).reqLog.any (fun r_1 => r_1.ver == r.2.2.1 && isAncestor acc.dag r.2.2.2 r_1.mainAt)) = true
          · simp only [hcond, ↓reduceIte]; exact hacc
          · simp only [hcond, Bool.false_eq_true, ↓reduceIte]; exact trunkInv_localLand hacc m r.2.2.1
      exact hfold revs s ht
  | killSync m =>
    have hfb := step_fullBasicInv ht.toFullBasicInv (.killSync m)
    unfold step doKillSync at hfb ⊢; dsimp only at hfb ⊢
    let ms' : MachineState := { s.machines m with sync := SyncTmp.empty }
    have hlr' : ∀ x c, isLocalReach { s with machines := updMachine s.machines m ms' } x c →
        isLocalReach s x c := fun x c h => by
      unfold isLocalReach at h ⊢; dsimp only at h; by_cases hxm : x = m
      · subst hxm; rw [updMachine_same] at h
        rcases h with h1 | ⟨_, h2, _⟩; exact Or.inl h1; cases h2
      · rw [updMachine_other hxm] at h; exact h
    refine {
      toFullBasicInv := hfb
      sharedSome := ht.sharedSome
      zeroAnc := ht.zeroAnc
      noForged := ht.noForged
      lastSharedAnc := fun x s0 r0 hr0 hx => by
        dsimp only at hx; by_cases hxm : x = m
        · subst hxm; rw [updMachine_same] at hx; cases hx
        · rw [updMachine_other hxm] at hx; exact ht.lastSharedAnc x s0 r0 hr0 hx
      landCreatorMain := fun c ch ver cr hl => by
        dsimp only; by_cases hcm : cr = m
        · subst hcm; rw [updMachine_same]; exact ht.landCreatorMain c ch ver cr hl
        · rw [updMachine_other hcm]; exact ht.landCreatorMain c ch ver cr hl
      landCreatorKnown := fun c ch ver cr hl => by
        dsimp only; by_cases hcm : cr = m
        · subst hcm; rw [updMachine_same]; exact ht.landCreatorKnown c ch ver cr hl
        · rw [updMachine_other hcm]; exact ht.landCreatorKnown c ch ver cr hl
      unsharedLandOwner := fun x c ch ver cr r0 hr0 hlr hl hf =>
        ht.unsharedLandOwner x c ch ver cr r0 hr0 (hlr' x c hlr) hl hf
      sharedLandKnown := fun x s0 r0 c ch ver cr hr0 hx hlr hl hanc => by
        dsimp only at hx; by_cases hxm : x = m
        · subst hxm; rw [updMachine_same] at hx; cases hx
        · rw [updMachine_other hxm] at hx; exact ht.sharedLandKnown x s0 r0 c ch ver cr hr0 hx (hlr' x c hlr) hl hanc
      unsharedMainSingleParent := fun x c r0 hr0 hc1 hc2 => by
        dsimp only at hc1; by_cases hxm : x = m
        · subst hxm; rw [updMachine_same] at hc1; exact ht.unsharedMainSingleParent x c r0 hr0 hc1 hc2
        · rw [updMachine_other hxm] at hc1; exact ht.unsharedMainSingleParent x c r0 hr0 hc1 hc2
      mainAboveLastSharedSingleParent := fun x s0 c hx hc1 hc2 => by
        dsimp only at hx hc1; by_cases hxm : x = m
        · subst hxm; rw [updMachine_same] at hx; cases hx
        · rw [updMachine_other hxm] at hx hc1; exact ht.mainAboveLastSharedSingleParent x s0 c hx hc1 hc2
      pendingMergeShape := fun x mc r0 hr0 hpmc => by
        dsimp only at hpmc ⊢; by_cases hxm : x = m
        · subst hxm; rw [updMachine_same] at hpmc; cases hpmc
        · rw [updMachine_other hxm] at hpmc ⊢; exact ht.pendingMergeShape x mc r0 hr0 hpmc
      syncRevertInv := fun r ts cr r0 hr0 hr => by
        have ⟨hr1, hall⟩ := ht.syncRevertInv r ts cr r0 hr0 hr
        dsimp only; by_cases hcm : cr = m
        · subst hcm; rw [updMachine_same]
          exact ⟨hr1, fun t htMem => by
            have ⟨h2, h3, h4, h5, _⟩ := hall t htMem
            exact ⟨h2, h3, h4, h5, fun _ h => by cases h⟩⟩
        · rw [updMachine_other hcm]; exact ⟨hr1, hall⟩
    }
  | setOnline m on =>
    exact trunkInv_upd_meta ht (step_fullBasicInv ht.toFullBasicInv (.setOnline m on)) rfl rfl rfl (fun _ h => h)
  | setPreLandBlock m b =>
    exact trunkInv_upd_meta ht (step_fullBasicInv ht.toFullBasicInv (.setPreLandBlock m b)) rfl rfl rfl (fun _ h => h)
  | forgetMachine target =>
    exact { ht with toFullBasicInv := step_fullBasicInv ht.toFullBasicInv (.forgetMachine target) }
  | reinstallMachine m =>
    have hfb := step_fullBasicInv ht.toFullBasicInv (.reinstallMachine m)
    unfold step doReinstallMachine at hfb ⊢; dsimp only at hfb ⊢
    cases h1 : (!(s.machines m).online || (s.machines m).dupMachine) with
    | true => simp only [↓reduceIte]; exact ht
    | false =>
      simp only [h1, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      have ht' := trunkInv_upd_meta ht (m := m) (ms' := { s.machines m with
        forgotten := false
        sheetSeq := max (s.machines m).sheetSeq (match findRemoteSheet s.remote.sheets m with | some rs => rs.seq | none => 0) + 1
        selfSheetCopy := some (.active (buildStatusSheetAt {} s.dag m (s.machines m) (max (s.machines m).sheetSeq (match findRemoteSheet s.remote.sheets m with | some rs => rs.seq | none => 0) + 1)))
        selfSheetSeen := some (.active (buildStatusSheetAt {} s.dag m (s.machines m) (max (s.machines m).sheetSeq (match findRemoteSheet s.remote.sheets m with | some rs => rs.seq | none => 0) + 1))) })
        { toBasicInv := { hfb.toBasicInv with vrefsLt := ht.vrefsLt }, changeLatestLt := hfb.changeLatestLt }
        rfl rfl rfl (fun _ h => h)
      exact { ht' with toFullBasicInv := hfb }
  | deliverStaleSheet m o rs =>
    have hfb := step_fullBasicInv ht.toFullBasicInv (.deliverStaleSheet m o rs)
    unfold step doDeliverStaleSheet at hfb ⊢; dsimp only at hfb ⊢
    cases h1 : (o == m || (s.machines m).forgotten || (s.machines m).dupMachine) with
    | true => simp only [↓reduceIte]; exact ht
    | false =>
      simp only [h1, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      exact trunkInv_upd_meta ht hfb rfl rfl rfl (fun _ h => h)
  | loseSelfSeq m =>
    exact trunkInv_upd_meta ht (step_fullBasicInv ht.toFullBasicInv (.loseSelfSeq m)) rfl rfl rfl (fun _ h => h)

/-- Every reachable state under `cfg = {}` and `Act.isNormal` satisfies `TrunkInv`. -/
theorem reach_trunkInv {s : State} (hr : Reach {} (fun a => a.isNormal = true) s) :
    TrunkInv s := by
  induction hr with
  | init => exact initState_trunkInv
  | step a ha _ ih => exact step_trunkInv ih ha

end Multi
