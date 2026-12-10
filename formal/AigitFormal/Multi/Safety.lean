import AigitFormal.Multi.InvSync

/-!
# Multi-machine protocol: Safety properties 1 and 6 (Round 2)

Proves:
* **Property 1 (共有主干只往前走)**: `step_shared_append_only`, `run_shared_append_only`,
  `reach_shared_some`, and `shared_append_only_after_reset` (F-05: once repopulated after a
  remote reset or force-push, `remote.shared` is append-only again).
* **Property 6 (各台认的一样)**: `cached_landings_eq_computed`, `find_computeLandings`, and
  `agreed_landing_records` (holds unconditionally, even after `resetRemote`/`forcePushRemote`).
  Late-version recovery (`late_version_recovers_landing`) is in `LateVersion.lean`.
-/

namespace Multi

/-! ## Property 1: Shared trunk is append-only (`共有主干只往前走`) -/

private theorem kernelLandVersion_remote_eq (cfg : Cfg) (s : State) (m : MachineId)
    (ver : CommitId) : (kernelLandVersion cfg s m ver).remote = s.remote := by
  unfold kernelLandVersion; dsimp only
  split
  · rfl
  · cases commitVersionInfo s.dag ver with
    | none => rfl
    | some info =>
      dsimp only
      cases findChange (s.machines m).changes info.1 with
      | none => rfl
      | some _ =>
        dsimp only
        split
        · rfl
        · split
          · rfl
          · split
            · rfl
            · split
              · rfl
              · cases merge3Tree (treeOf s.dag info.2.2.2) (treeOf s.dag ver) (treeOf s.dag (s.machines m).main) with
                | conflict _ => rfl
                | ok _ => dsimp only; split <;> rfl

private theorem kernelRevertLanding_remote_eq (cfg : Cfg) (s : State) (m : MachineId)
    (lc : CommitId) (sb : Option MachineId) {s' : State}
    (hok : kernelRevertLanding cfg s m lc sb = .ok s') : s'.remote = s.remote := by
  unfold kernelRevertLanding at hok; dsimp only at hok
  split at hok
  · split at hok
    · cases hok
    · split at hok
      · cases hok
      · split at hok
        · cases hok
        · split at hok
          · cases hok
          · injection hok with heq; rw [← heq]
  · cases hok

private theorem kernelRollback_remote_eq (cfg : Cfg) (s : State) (m : MachineId)
    (target : CommitId) (sb : Option MachineId) {s' : State}
    (hok : kernelRollback cfg s m target sb = .ok s') : s'.remote = s.remote := by
  unfold kernelRollback at hok; dsimp only at hok
  split at hok
  · cases hok
  · split at hok
    · cases hok
    · split at hok
      · cases hok
      · injection hok with heq; rw [← heq]

private theorem revertWithBlockers_remote_eq (cfg : Cfg) (s : State) (m : MachineId)
    (locals : List CommitId) : ∀ fuel target,
    (revertWithBlockers cfg s m locals fuel target).remote = s.remote
  | 0, _ => rfl
  | fuel + 1, target => by
    unfold revertWithBlockers
    cases hk : kernelRevertLanding cfg s m target (some m) with
    | ok s' => dsimp only; exact kernelRevertLanding_remote_eq cfg s m target (some m) hk
    | preLandBlocked => rfl
    | noop => rfl
    | conflict _ =>
      dsimp only; split
      · exact revertWithBlockers_remote_eq cfg s m locals fuel _
      · rfl

private theorem rollbackLostRace_remote_eq (cfg : Cfg) (s : State) (m : MachineId)
    (sh mb : CommitId) (cfiles : List FileId) :
    (rollbackLostRace cfg s m sh mb cfiles).remote = s.remote := by
  unfold rollbackLostRace; dsimp only
  split
  · rfl
  · split
    · rfl
    · rename_i target _ _
      cases hrb : kernelRollback cfg s m target (some m) with
      | ok s' => dsimp only; exact kernelRollback_remote_eq cfg s m target (some m) hrb
      | preLandBlocked => rfl
      | noop => rfl

theorem nonPush_remote_shared_eq {cfg : Cfg} {s : State} {a : Act}
    (hnp : ∀ m la, a ≠ .syncPush m la)
    (hnr : a ≠ .resetRemote)
    (hnf : ∀ t, a ≠ .forcePushRemote t)
    (hnd : ∀ p tag edits frg, a ≠ .remoteDirectCommit p tag edits frg) :
    (step cfg s a).remote.shared = s.remote.shared := by
  cases a with
  | syncPush m la => exact absurd rfl (hnp m la)
  | resetRemote => exact absurd rfl hnr
  | forcePushRemote t => exact absurd rfl (hnf t)
  | remoteDirectCommit p tag edits frg => exact absurd rfl (hnd p tag edits frg)
  | localPublish m ch base edits =>
    unfold step doLocalPublish; dsimp only
    split
    · rfl
    · cases findChange (s.machines m).changes ch with
      | none => rfl
      | some _ => dsimp only; split <;> rfl
  | localClose m ch reason =>
    unfold step doLocalClose; dsimp only
    cases findChange (s.machines m).changes ch with
    | none => rfl
    | some _ =>
      dsimp only
      split
      · rfl
      · split <;> rfl
  | localLand m ver => exact congrArg RemoteState.shared (kernelLandVersion_remote_eq cfg s m ver)
  | localRevert m lc =>
    dsimp only [step]
    cases h : kernelRevertLanding cfg s m lc none with
    | ok s' => exact congrArg RemoteState.shared (kernelRevertLanding_remote_eq cfg s m lc none h)
    | _ => rfl
  | localRollback m target =>
    dsimp only [step]
    cases h : kernelRollback cfg s m target none with
    | ok s' => exact congrArg RemoteState.shared (kernelRollback_remote_eq cfg s m target none h)
    | _ => rfl
  | localGitCommit _ _ _ => rfl
  | syncAsk m => unfold step doSyncAsk; dsimp only; split <;> rfl
  | syncPull m =>
    unfold step doSyncPull; dsimp only
    split
    · rfl
    · split <;> rfl
  | syncComputeMerge m =>
    unfold step doSyncComputeMerge; dsimp only
    split
    · rfl
    · cases (s.machines m).sync.lastShared with
      | none => rfl
      | some sh0 =>
        dsimp only
        split
        · rfl
        · split
          · rfl
          · split
            · split <;> rfl
            · cases merge3Tree (treeOf s.dag (mergeBase s.dag sh0 (s.machines m).main))
                  (treeOf s.dag sh0) (treeOf s.dag (s.machines m).main) with
              | ok _ => dsimp only; split <;> rfl
              | conflict cfiles =>
                dsimp only; split
                · split
                  · exact congrArg RemoteState.shared (revertWithBlockers_remote_eq cfg s m _ _ _)
                  · rfl
                · exact congrArg RemoteState.shared (rollbackLostRace_remote_eq cfg s m sh0 _ cfiles)
  | syncAdvanceLocal m =>
    unfold step doSyncAdvanceLocal; dsimp only
    split
    · rfl
    · cases (s.machines m).sync.lastShared with
      | none => rfl
      | some _ =>
        dsimp only; split
        · rfl
        · unfold kernelAdvanceShared; dsimp only; split <;> rfl
  | syncReceiveVersions m => unfold step doSyncReceiveVersions; dsimp only; split <;> rfl
  | syncCloseRemote m => unfold step doSyncCloseRemote; dsimp only; split <;> rfl
  | syncReenqueueReverted m =>
    unfold step doSyncReenqueueReverted; dsimp only
    split
    · rfl
    · generalize pendingSyncReverts cfg.ignoreSyncOwner (!cfg.reenqueueBeforeShared)
        (!cfg.reenqueueBeforeShared && !cfg.reenqueueWithoutMainCatchup)
        s.dag (s.machines m).sync.lastShared (s.machines m).main m = revs
      have hfold : ∀ (rs : List (CommitId × CommitId × CommitId × CommitId)) (acc : State),
          (rs.foldl (fun acc (_, targetL, ver, entryC) =>
            let mcur := acc.machines m
            let alreadyLive := match commitLanding acc.dag targetL with
              | some (ch, _) => liveVersion cfg.naiveDoubleLandRevert acc.dag mcur.main ch ver
              | none         => false
            let alreadyAsked :=
              if cfg.dedupOnlySameMain then false
              else mcur.reqLog.any (fun r => r.ver == ver && isAncestor acc.dag entryC r.mainAt)
            if alreadyLive || alreadyAsked then acc
            else kernelLandVersion cfg acc m ver) acc).remote.shared = acc.remote.shared := by
        intro rs; induction rs with
        | nil => intro _; rfl
        | cons r rest ih =>
          intro acc; simp only [List.foldl_cons]; rw [ih]
          by_cases hcond : ((match commitLanding acc.dag r.2.1 with
            | some (ch, _) => liveVersion cfg.naiveDoubleLandRevert acc.dag (acc.machines m).main ch r.2.2.1
            | none => false) ||
            if cfg.dedupOnlySameMain then false
            else (acc.machines m).reqLog.any (fun r_1 => r_1.ver == r.2.2.1 && isAncestor acc.dag r.2.2.2 r_1.mainAt)) = true
          · simp only [hcond, ↓reduceIte]
          · simp only [hcond, Bool.false_eq_true, ↓reduceIte]
            exact congrArg RemoteState.shared (kernelLandVersion_remote_eq cfg acc m r.2.2.1)
      exact hfold revs s
  | killSync _ => rfl
  | setOnline _ _ => rfl
  | setPreLandBlock _ _ => rfl
  | forgetMachine _ => rfl
  | reinstallMachine m => unfold step doReinstallMachine; dsimp only; split <;> rfl
  | deliverStaleSheet m _ _ => unfold step doDeliverStaleSheet; dsimp only; split <;> rfl
  | loseSelfSeq _ => rfl
  | dupSitePush _ _ _ _ =>
    unfold step doDupSitePush; dsimp only
    have hite : ∀ (b : Bool) (shs : List (MachineId × RemoteSheet)),
        (if b then s else { s with remote := { s.remote with sheets := shs } }).remote.shared =
        s.remote.shared := fun b _ => by cases b <;> rfl
    exact hite _ _

/-- Single-step append-only guarantee for `remote.shared` under `Act.noForcePush` (any `cfg`). -/
theorem step_shared_append_only {cfg : Cfg} {s : State} (hb : BasicInv cfg s)
    {a : Act} (hnfp : a.noForcePush = true) {sh : CommitId}
    (hsh : s.remote.shared = some sh) :
    ∃ sh', (step cfg s a).remote.shared = some sh' ∧
      isAncestor (step cfg s a).dag sh sh' = true := by
  have hshLt : sh < s.dag.length := hb.sharedLt sh hsh
  have hrefl : isAncestor s.dag sh sh = true := isAncestor_refl s.dag sh
  cases ha : a with
  | resetRemote => rw [ha] at hnfp; simp [Act.noForcePush] at hnfp
  | forcePushRemote _ => rw [ha] at hnfp; simp [Act.noForcePush] at hnfp
  | syncPush m la =>
    unfold step doSyncPush; dsimp only
    split
    · exact ⟨sh, hsh, hrefl⟩
    · split
      · exact ⟨sh, hsh, hrefl⟩
      · have hres : ∃ sh',
            (match pushTargetOf s m with
              | none => (s.remote.shared, (s.machines m).sync.lastShared)
              | some t =>
                if (match s.remote.shared with | none => true | some cur => isAncestor s.dag cur t) then
                  (some t, if la then none else some t)
                else (s.remote.shared, (s.machines m).sync.lastShared)).1 = some sh' ∧
            isAncestor s.dag sh sh' = true := by
          cases pushTargetOf s m with
          | none => exact ⟨sh, hsh, hrefl⟩
          | some t =>
            dsimp only; rw [hsh]; dsimp only
            by_cases hanc : isAncestor s.dag sh t = true
            · simp only [hanc, ↓reduceIte]; exact ⟨t, rfl, hanc⟩
            · simp only [hanc, Bool.false_eq_true, ↓reduceIte]; exact ⟨sh, rfl, hrefl⟩
        split <;> exact hres
  | remoteDirectCommit p tag edits frg =>
    unfold step doRemoteDirectCommit; dsimp only
    split
    · rename_i hcond
      unfold remoteDirectOk at hcond; dsimp only at hcond
      rw [Bool.and_eq_true, Bool.and_eq_true, hsh] at hcond
      have hpEq : p = sh := beq_iff_eq.mp hcond.1.2
      subst hpEq
      let node : CommitNode := { parents := [p], kind := .git 999 tag frg, tree := applyEdits (treeOf s.dag p) edits }
      have hwf' := internCommit_wf hb.dagWf (node := node) (fun x hx => by
        simp only [node, List.mem_singleton] at hx; subst hx; exact hshLt)
      refine ⟨(internCommit s.dag node).2, rfl, ?_⟩
      have hpar : p ∈ parentsOf (internCommit s.dag node).1 (internCommit s.dag node).2 := by
        unfold parentsOf; rw [internCommit_node s.dag node]; simp [node]
      exact isAncestor_parent hwf' hpar
    · exact ⟨sh, hsh, hrefl⟩
  | _ =>
    rw [← ha]
    have hp := step_dagPrefix cfg s a
    have hrem := nonPush_remote_shared_eq (cfg := cfg) (s := s) (a := a)
      (fun _ _ h => by rw [h] at ha; cases ha) (by intro h; rw [h] at ha; cases ha)
      (fun _ h => by rw [h] at ha; cases ha) (fun _ _ _ _ h => by rw [h] at ha; cases ha)
    refine ⟨sh, by rw [hrem, hsh], ?_⟩
    rw [isAncestor_prefix hb.dagWf hp hshLt]; exact hrefl

theorem run_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s) (acts : List Act) :
    FullBasicInv cfg (run cfg s acts) := by
  induction acts generalizing s with
  | nil => exact hi
  | cons a rest ih => exact ih (step_fullBasicInv hi a)

/-- Multi-step append-only guarantee for `remote.shared` under `Act.noForcePush`. -/
theorem run_shared_append_only {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (acts : List Act) (hnfp : ∀ a ∈ acts, a.noForcePush = true) {sh : CommitId}
    (hsh : s.remote.shared = some sh) :
    ∃ sh', (run cfg s acts).remote.shared = some sh' ∧
      isAncestor (run cfg s acts).dag sh sh' = true := by
  induction acts generalizing s sh with
  | nil => exact ⟨sh, hsh, isAncestor_refl s.dag sh⟩
  | cons a rest ih =>
    simp only [run, List.foldl_cons]
    have ha := hnfp a (List.Mem.head _)
    have ⟨sh1, hsh1, hanc1⟩ := step_shared_append_only hi.toBasicInv ha hsh
    have hi1 := step_fullBasicInv hi a
    have ⟨sh2, hsh2, hanc2⟩ := ih hi1 (fun x hx => hnfp x (List.Mem.tail _ hx)) hsh1
    have hpRest := run_dagPrefix cfg (step cfg s a) rest
    have hsh1Lt : sh1 < (step cfg s a).dag.length := hi1.sharedLt sh1 hsh1
    have hanc1' : isAncestor (run cfg (step cfg s a) rest).dag sh sh1 = true := by
      rw [isAncestor_prefix hi1.dagWf hpRest hsh1Lt]; exact hanc1
    have hwf2 := (run_fullBasicInv hi1 rest).dagWf
    exact ⟨sh2, hsh2, isAncestor_trans hwf2 hanc1' hanc2⟩

/-- F-05 corollary: even after arbitrary faults including `resetRemote` and `forcePushRemote`,
as soon as `remote.shared` is populated (`some sh`), every subsequent `noForcePush` suffix
keeps `remote.shared` append-only. -/
theorem shared_append_only_after_reset {cfg : Cfg} {allowed : Act → Prop} {s : State}
    (hr : Reach cfg allowed s) {sh : CommitId} (hsh : s.remote.shared = some sh)
    (acts : List Act) (hnfp : ∀ a ∈ acts, a.noForcePush = true) :
    ∃ sh', (run cfg s acts).remote.shared = some sh' ∧
      isAncestor (run cfg s acts).dag sh sh' = true :=
  run_shared_append_only (reach_fullBasicInv hr) acts hnfp hsh

/-- Under `Act.noForcePush`, `remote.shared` is always populated (`some sh`). -/
theorem reach_shared_some {cfg : Cfg} {s : State}
    (hr : Reach cfg (fun a => a.noForcePush = true) s) :
    ∃ sh, s.remote.shared = some sh := by
  induction hr with
  | init => exact ⟨0, rfl⟩
  | step a ha hr' ih =>
    rcases ih with ⟨sh, hsh⟩
    have ⟨sh', hsh', _⟩ := step_shared_append_only (reach_basicInv hr') ha hsh
    exact ⟨sh', hsh'⟩

/-! ## Property 6: Machines agree on landing records (`各台认的一样`) -/

/-- The cached landing records of every machine equal the history-derived `computeLandings`. -/
theorem cached_landings_eq_computed {cfg : Cfg} {allowed : Act → Prop} {s : State}
    (hr : Reach cfg allowed s) (m : MachineId) :
    (s.machines m).cachedLandings =
      computeLandings cfg.naiveDoubleLandRevert s.dag (s.machines m).main (s.machines m).knownVersions :=
  (reach_basicInv hr).landingsMatch m

def landingRecFor (naive : Bool) (d : Dag) (tip v : CommitId) : Option LandingRec :=
  match commitVersionInfo d v with
  | some (ch, _, _, _) =>
    let cs := landingCommitsFor d tip ch v
    if cs.isEmpty then none
    else some { ver := v, change := ch, live := liveVersion naive d tip ch v, commits := cs }
  | none => none

private theorem computeLandings_eq_filterMap (naive : Bool) (d : Dag) (tip : CommitId)
    (kvs : List CommitId) :
    computeLandings naive d tip kvs = kvs.filterMap (landingRecFor naive d tip) := rfl

private theorem landingRecFor_ver {naive : Bool} {d : Dag} {tip v : CommitId} {rec : LandingRec}
    (h : landingRecFor naive d tip v = some rec) : rec.ver = v := by
  unfold landingRecFor at h; dsimp only at h
  cases hvi : commitVersionInfo d v with
  | none => rw [hvi] at h; cases h
  | some _ =>
    rw [hvi] at h; dsimp only at h
    split at h
    · cases h
    · injection h with heq; rw [← heq]

private theorem find_computeLandings_of_none (naive : Bool) (d : Dag) (tip v : CommitId)
    (hnone : landingRecFor naive d tip v = none) :
    ∀ kvs : List CommitId,
      (computeLandings naive d tip kvs).find? (fun r => r.ver == v) = none := by
  intro kvs; induction kvs with
  | nil => rfl
  | cons x rest ih =>
    rw [computeLandings_eq_filterMap, List.filterMap_cons]
    cases hx : landingRecFor naive d tip x with
    | none => exact ih
    | some rec =>
      have hver : rec.ver = x := landingRecFor_ver hx
      have hne : x ≠ v := by intro h; subst h; rw [hnone] at hx; cases hx
      simp only [List.find?, hver, beq_false_of_ne hne]; exact ih

theorem find_computeLandings (naive : Bool) (d : Dag) (tip v : CommitId) :
    ∀ kvs : List CommitId, v ∈ kvs →
      (computeLandings naive d tip kvs).find? (fun r => r.ver == v) = landingRecFor naive d tip v := by
  intro kvs; induction kvs with
  | nil => intro h; cases h
  | cons x rest ih =>
    intro hmem; rw [computeLandings_eq_filterMap, List.filterMap_cons]
    by_cases hxv : x = v
    · subst hxv
      cases hx : landingRecFor naive d tip x with
      | none => exact find_computeLandings_of_none naive d tip x hx rest
      | some rec =>
        have hver : rec.ver = x := landingRecFor_ver hx
        simp only [List.find?, hver, beq_self_eq_true]
    · simp only [List.mem_cons] at hmem
      rcases hmem with rfl | hrest
      · exact absurd rfl hxv
      · cases hx : landingRecFor naive d tip x with
        | none => exact ih hrest
        | some rec =>
          have hver : rec.ver = x := landingRecFor_ver hx
          simp only [List.find?, hver, beq_false_of_ne hxv]; exact ih hrest

/-- Two machines at the same trunk commit compute the exact same `LandingRec` for every version
present in both centers (holds unconditionally, even after `resetRemote`/`forcePushRemote`, F-05). -/
theorem agreed_landing_records {cfg : Cfg} {allowed : Act → Prop} {s : State}
    (hr : Reach cfg allowed s) {m1 m2 : MachineId} {v : CommitId}
    (hmain : (s.machines m1).main = (s.machines m2).main)
    (hv1 : v ∈ (s.machines m1).knownVersions)
    (hv2 : v ∈ (s.machines m2).knownVersions) :
    (s.machines m1).cachedLandings.find? (fun r => r.ver == v) =
      (s.machines m2).cachedLandings.find? (fun r => r.ver == v) := by
  rw [cached_landings_eq_computed hr m1, cached_landings_eq_computed hr m2,
      find_computeLandings _ _ _ v _ hv1, find_computeLandings _ _ _ v _ hv2, hmain]

end Multi
