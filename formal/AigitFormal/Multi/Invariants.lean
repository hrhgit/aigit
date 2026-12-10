import AigitFormal.Multi.Model

/-!
# Multi-machine protocol: core state invariants (`BasicInv`) and DAG monotonicity

Proves for EVERY configuration `cfg` and EVERY adversary action `a : Act` (including faults):
* `step_dagPrefix`: `s.dag` only ever grows by appending (`DagPrefix s.dag (step cfg s a).dag`).
* Helper lemmas for `internCommit_revertTargets`, `basicInv_updMachine_dag`,
  `kernelLandVersion_dagPrefix`, `kernelRevertLanding_dagPrefix`, `revertWithBlockers_dagPrefix`,
  and `receiveOneVersion_preserves`.
-/

namespace Multi

/-- Core structural invariant preserved by every single action under any `cfg`. -/
structure BasicInv (cfg : Cfg) (s : State) : Prop where
  dagWf          : DagWf s.dag
  revertTargets  : RevertTargetsLt s.dag
  sharedLt       : ∀ sh, s.remote.shared = some sh → sh < s.dag.length
  mainLt         : ∀ m, (s.machines m).main < s.dag.length
  lastSharedLt   : ∀ m sh, (s.machines m).sync.lastShared = some sh → sh < s.dag.length
  pendingMergeLt : ∀ m mc, (s.machines m).sync.pendingMerge = some mc → mc < s.dag.length
  knownVerLt     : ∀ m v, v ∈ (s.machines m).knownVersions → v < s.dag.length
  vrefsLt        : ∀ vr ∈ s.remote.versionRefs, vr.ver < s.dag.length
  landingsMatch  : ∀ m, (s.machines m).cachedLandings =
    computeLandings cfg.naiveDoubleLandRevert s.dag (s.machines m).main (s.machines m).knownVersions

theorem initState_basicInv (cfg : Cfg) : BasicInv cfg initState where
  dagWf          := initDag_wf
  revertTargets  := by
    intro c t hc ht
    cases c with
    | zero => simp [initState, initDag, initNode, commitRevertTarget] at ht
    | succ k => simp [initState, initDag] at hc
  sharedLt       := by intro sh h; simp [initState] at h; subst h; decide
  mainLt         := by intro m; simp [initState, initDag]
  lastSharedLt   := by intro m sh h; simp [initState] at h
  pendingMergeLt := by intro m mc h; simp [initState] at h
  knownVerLt     := by intro m v h; cases h
  vrefsLt        := by intro vr h; cases h
  landingsMatch  := by intro m; rfl

/-! ## Helper lemmas for interning, list updates, and `reconcileChangesOnMain` -/

theorem mem_appendUnique [BEq α] [LawfulBEq α] {xs : List α} {x y : α} :
    y ∈ appendUnique xs x → y ∈ xs ∨ y = x := by
  unfold appendUnique
  split
  · exact Or.inl
  · intro h
    rw [List.mem_append, List.mem_singleton] at h
    exact h

theorem internCommit_revertTargets {d : Dag} (hrt : RevertTargetsLt d) {node : CommitNode}
    (hnode : ∀ t, (match node.kind with
      | .revert target _ => some target
      | .git _ _ (some (.revert target)) => some target
      | _ => none) = some t → t < d.length) :
    RevertTargetsLt (internCommit d node).1 := by
  unfold internCommit
  split
  · exact hrt
  · intro c t hc ht
    by_cases hlt : c < d.length
    · rw [commitRevertTarget_prefix ⟨by simp, fun i hi => List.getElem?_append_left hi⟩ hlt] at ht
      exact Nat.lt_of_lt_of_le (hrt c t hlt ht) (by simp)
    · have hge : d.length ≤ c := Nat.le_of_not_lt hlt
      unfold commitRevertTarget at ht
      rw [List.getElem?_append_right hge] at ht
      cases hsub : c - d.length with
      | zero =>
        rw [hsub] at ht
        simp at ht
        exact Nat.lt_of_lt_of_le (hnode t ht) (by simp)
      | succ k =>
        rw [hsub] at ht; simp at ht

/-- Extending only `s.dag` by a prefix (and updating machine `m`) preserves `BasicInv`
once machine `m`'s new state satisfies the per-machine bounds and `landingsMatch`. -/
theorem basicInv_updMachine_dag {cfg : Cfg} {s : State} (hi : BasicInv cfg s)
    {d' : Dag} (hp : DagPrefix s.dag d') (hwf' : DagWf d') (hrt' : RevertTargetsLt d')
    {m : MachineId} {ms' : MachineState}
    (hmain : ms'.main < d'.length)
    (hls : ∀ sh, ms'.sync.lastShared = some sh → sh < d'.length)
    (hpm : ∀ mc, ms'.sync.pendingMerge = some mc → mc < d'.length)
    (hkv : ∀ v ∈ ms'.knownVersions, v < d'.length)
    (hland : ms'.cachedLandings = computeLandings cfg.naiveDoubleLandRevert d' ms'.main ms'.knownVersions) :
    BasicInv cfg { s with dag := d', machines := updMachine s.machines m ms' } where
  dagWf := hwf'
  revertTargets := hrt'
  sharedLt := fun sh h => Nat.lt_of_lt_of_le (hi.sharedLt sh h) hp.1
  mainLt := fun x => by
    dsimp only
    by_cases hxm : x = m
    · subst hxm; simp [hmain]
    · rw [updMachine_other hxm]; exact Nat.lt_of_lt_of_le (hi.mainLt x) hp.1
  lastSharedLt := fun x sh h => by
    dsimp only at h ⊢
    by_cases hxm : x = m
    · subst hxm; simp at h; exact hls sh h
    · rw [updMachine_other hxm] at h; exact Nat.lt_of_lt_of_le (hi.lastSharedLt x sh h) hp.1
  pendingMergeLt := fun x mc h => by
    dsimp only at h ⊢
    by_cases hxm : x = m
    · subst hxm; simp at h; exact hpm mc h
    · rw [updMachine_other hxm] at h; exact Nat.lt_of_lt_of_le (hi.pendingMergeLt x mc h) hp.1
  knownVerLt := fun x v h => by
    dsimp only at h ⊢
    by_cases hxm : x = m
    · subst hxm; simp at h; exact hkv v h
    · rw [updMachine_other hxm] at h; exact Nat.lt_of_lt_of_le (hi.knownVerLt x v h) hp.1
  vrefsLt := fun vr h => Nat.lt_of_lt_of_le (hi.vrefsLt vr h) hp.1
  landingsMatch := fun x => by
    dsimp only
    by_cases hxm : x = m
    · subst hxm; simp [hland]
    · rw [updMachine_other hxm]
      rw [computeLandings_prefix hi.dagWf hi.revertTargets hp _ (hi.mainLt x) (hi.knownVerLt x)]
      exact hi.landingsMatch x

theorem reconcileChangesOnMain_landings (cfg : Cfg) (d : Dag) (m : MachineId) (ms : MachineState) :
    (reconcileChangesOnMain cfg d m ms).cachedLandings =
    computeLandings cfg.naiveDoubleLandRevert d (reconcileChangesOnMain cfg d m ms).main
      (reconcileChangesOnMain cfg d m ms).knownVersions := rfl

/-! ## Append-only DAG lemmas (`step_dagPrefix`) -/

theorem kernelLandVersion_dagPrefix (cfg : Cfg) (s : State) (m : MachineId) (ver : CommitId) :
    DagPrefix s.dag (kernelLandVersion cfg s m ver).dag := by
  unfold kernelLandVersion
  dsimp only
  split
  · exact DagPrefix.refl _
  · split
    · exact DagPrefix.refl _
    · split
      · exact DagPrefix.refl _
      · split
        · exact DagPrefix.refl _
        · split
          · exact DagPrefix.refl _
          · split
            · exact DagPrefix.refl _
            · split
              · exact DagPrefix.refl _
              · split
                · exact DagPrefix.refl _
                · split
                  · exact DagPrefix.refl _
                  · exact internCommit_prefix _ _

theorem kernelRevertLanding_dagPrefix (cfg : Cfg) (s : State) (m : MachineId)
    (landCommit : CommitId) (syncBy : Option MachineId) :
    DagPrefix s.dag (kernelRevertLanding cfg s m landCommit syncBy).1.dag := by
  unfold kernelRevertLanding
  dsimp only
  split
  · split
    · exact DagPrefix.refl _
    · split
      · exact DagPrefix.refl _
      · split
        · exact DagPrefix.refl _
        · split
          · exact DagPrefix.refl _
          · exact internCommit_prefix _ _
  · exact DagPrefix.refl _

theorem revertWithBlockers_dagPrefix (cfg : Cfg) (s : State) (m : MachineId)
    (locals : List CommitId) (fuel : Nat) (target : CommitId) :
    DagPrefix s.dag (revertWithBlockers cfg s m locals fuel target).dag := by
  induction fuel generalizing target with
  | zero => exact DagPrefix.refl _
  | succ k ih =>
    unfold revertWithBlockers
    cases hrev : kernelRevertLanding cfg s m target (some m) with
    | mk s' res =>
      dsimp only
      cases res with
      | none =>
        have hp := kernelRevertLanding_dagPrefix cfg s m target (some m)
        rw [hrev] at hp
        exact hp
      | some blockFiles =>
        dsimp only
        split
        · exact ih _
        · exact DagPrefix.refl _

theorem receiveOneVersion_preserves {cfg : Cfg} {d : Dag} {m : MachineId} {ms : MachineState}
    {ver : CommitId} {fl : Bool}
    (hver : ver < d.length) (hkv : ∀ v ∈ ms.knownVersions, v < d.length)
    (hland : ms.cachedLandings = computeLandings cfg.naiveDoubleLandRevert d ms.main ms.knownVersions) :
    (receiveOneVersion cfg d m ms ver fl).main = ms.main ∧
    (receiveOneVersion cfg d m ms ver fl).sync = ms.sync ∧
    (∀ v ∈ (receiveOneVersion cfg d m ms ver fl).knownVersions, v < d.length) ∧
    (receiveOneVersion cfg d m ms ver fl).cachedLandings =
      computeLandings cfg.naiveDoubleLandRevert d
        (receiveOneVersion cfg d m ms ver fl).main
        (receiveOneVersion cfg d m ms ver fl).knownVersions := by
  unfold receiveOneVersion
  dsimp only
  split
  · exact ⟨rfl, rfl, hkv, hland⟩
  · split
    · exact ⟨rfl, rfl, hkv, hland⟩
    · split
      · split
        · split
          · exact ⟨rfl, rfl, hkv, hland⟩
          · exact ⟨rfl, rfl, fun v hv => by
              rcases mem_appendUnique hv with h1 | rfl
              · exact hkv v h1
              · exact hver, rfl⟩
        · split
          · exact ⟨rfl, rfl, hkv, hland⟩
          · split
            · exact ⟨rfl, rfl, hkv, hland⟩
            · exact ⟨rfl, rfl, fun v hv => by
                rcases mem_appendUnique hv with h1 | rfl
                · exact hkv v h1
                · exact hver, rfl⟩
      · exact ⟨rfl, rfl, fun v hv => by
          rcases mem_appendUnique hv with h1 | rfl
          · exact hkv v h1
          · exact hver, rfl⟩

/-- Every single step extends `s.dag` monotonically (append-only commit graph). -/
theorem step_dagPrefix (cfg : Cfg) (s : State) (a : Act) :
    DagPrefix s.dag (step cfg s a).dag := by
  cases a with
  | localPublish m ch base edits =>
    dsimp only [step, doLocalPublish]
    split
    · exact DagPrefix.refl _
    · split
      · exact internCommit_prefix _ _
      · split
        · exact DagPrefix.refl _
        · exact internCommit_prefix _ _
  | localClose m ch =>
    dsimp only [step, doLocalClose]
    split
    · split <;> exact DagPrefix.refl _
    · exact DagPrefix.refl _
  | localLand m ver => exact kernelLandVersion_dagPrefix cfg s m ver
  | localRevert m lc => exact kernelRevertLanding_dagPrefix cfg s m lc none
  | localGitCommit m tag edits => exact internCommit_prefix _ _
  | syncAsk m =>
    dsimp only [step, doSyncAsk]
    split
    · exact DagPrefix.refl _
    · split <;> exact DagPrefix.refl _
  | syncPull m =>
    dsimp only [step, doSyncPull]
    split
    · exact DagPrefix.refl _
    · split <;> exact DagPrefix.refl _
  | syncComputeMerge m =>
    dsimp only [step, doSyncComputeMerge]
    split
    · exact DagPrefix.refl _
    · split
      · exact DagPrefix.refl _
      · split
        · exact DagPrefix.refl _
        · split
          · exact DagPrefix.refl _
          · split
            · split
              · exact internCommit_prefix _ _
              · exact DagPrefix.refl _
            · split
              · split
                · exact internCommit_prefix _ _
                · exact internCommit_prefix _ _
              · split
                · exact revertWithBlockers_dagPrefix _ _ _ _ _ _
                · exact DagPrefix.refl _
  | syncPush m la =>
    dsimp only [step, doSyncPush]
    split
    · exact DagPrefix.refl _
    · split <;> exact DagPrefix.refl _
  | syncAdvanceLocal m =>
    dsimp only [step, doSyncAdvanceLocal]
    split
    · exact DagPrefix.refl _
    · split
      · exact DagPrefix.refl _
      · split
        · exact DagPrefix.refl _
        · dsimp only [kernelAdvanceShared]; split <;> exact DagPrefix.refl _
  | syncReceiveVersions m =>
    dsimp only [step, doSyncReceiveVersions]
    split <;> exact DagPrefix.refl _
  | syncCloseRemote m =>
    dsimp only [step, doSyncCloseRemote]
    split <;> exact DagPrefix.refl _
  | syncReenqueueReverted m =>
    dsimp only [step, doSyncReenqueueReverted]
    split
    · exact DagPrefix.refl _
    · generalize pendingSyncReverts cfg.ignoreSyncOwner (!cfg.reenqueueBeforeShared)
        s.dag (s.machines m).sync.lastShared (s.machines m).main m = revs
      have hfold : ∀ (rs : List (CommitId × CommitId × CommitId × CommitId)) (acc : State),
          DagPrefix acc.dag (rs.foldl (fun acc (_, targetL, ver, entryC) =>
            let mcur := acc.machines m
            let alreadyLive := match commitLanding acc.dag targetL with
              | some (ch, _) => liveVersion cfg.naiveDoubleLandRevert acc.dag mcur.main ch ver
              | none         => false
            let alreadyAsked :=
              if cfg.dedupOnlySameMain then false
              else mcur.reqLog.any (fun r => r.ver == ver && isAncestor acc.dag entryC r.mainAt)
            if alreadyLive || alreadyAsked then acc
            else kernelLandVersion cfg acc m ver) acc).dag := by
        intro rs
        induction rs with
        | nil => intro acc; exact DagPrefix.refl _
        | cons r rest ih =>
          intro acc
          simp only [List.foldl_cons]
          apply DagPrefix.trans _ (ih _)
          by_cases hcond : ((match commitLanding acc.dag r.2.1 with
            | some (ch, _) => liveVersion cfg.naiveDoubleLandRevert acc.dag (acc.machines m).main ch r.2.2.1
            | none => false) ||
            if cfg.dedupOnlySameMain then false
            else (acc.machines m).reqLog.any (fun r_1 => r_1.ver == r.2.2.1 && isAncestor acc.dag r.2.2.2 r_1.mainAt)) = true
          · simp only [hcond, ↓reduceIte]; exact DagPrefix.refl _
          · simp only [hcond]; exact kernelLandVersion_dagPrefix _ _ _ _
      exact hfold revs s
  | killSync m => exact DagPrefix.refl _
  | setOnline m on => exact DagPrefix.refl _
  | resetRemote => exact DagPrefix.refl _
  | forcePushRemote t =>
    dsimp only [step, doForcePushRemote]
    split <;> exact DagPrefix.refl _
  | remoteDirectCommit p tag edits frg =>
    unfold step doRemoteDirectCommit
    dsimp only
    split
    · exact internCommit_prefix _ _
    · exact DagPrefix.refl _
  | forgetMachine t => exact DagPrefix.refl _
  | deliverStaleSheet m o sh =>
    dsimp only [step, doDeliverStaleSheet]
    split <;> exact DagPrefix.refl _

end Multi
