import AigitFormal.Multi.Invariants

/-!
# Multi-machine protocol: `FullBasicInv` and local/kernel step preservation (Round 2)

Extends `BasicInv` with `changeLatestLt` and proves preservation for all local kernel
operations (`doLocalPublish`, `doLocalClose`, `kernelLandVersion`, `kernelRevertLanding`,
`kernelRollback`, `revertWithBlockers`, `rollbackLostRace`, `doLocalGitCommit`,
`kernelAdvanceShared`). Sync and fault steps continue in `InvSync.lean`.
-/

namespace Multi

/-- Extended structural invariant adding `changeLatestLt` (every change's `latest` version commit
exists in `s.dag`). -/
structure FullBasicInv (cfg : Cfg) (s : State) : Prop extends BasicInv cfg s where
  changeLatestLt : ∀ m e, e ∈ (s.machines m).changes → e.latest < s.dag.length

theorem initState_fullBasicInv (cfg : Cfg) : FullBasicInv cfg initState where
  toBasicInv := initState_basicInv cfg
  changeLatestLt := by intro m e h; cases h

theorem mem_upsertChange {cs : List ChangeEntry} {entry e : ChangeEntry} :
    e ∈ upsertChange cs entry → e ∈ cs ∨ e = entry := by
  induction cs with
  | nil => simp [upsertChange]
  | cons x rest ih =>
    unfold upsertChange
    split
    · intro h
      simp only [List.mem_cons] at h
      rcases h with rfl | hrest
      · exact Or.inr rfl
      · exact Or.inl (List.Mem.tail _ hrest)
    · intro h
      simp only [List.mem_cons] at h
      rcases h with rfl | hrest
      · exact Or.inl (List.Mem.head _)
      · rcases ih hrest with h1 | h2
        · exact Or.inl (List.Mem.tail _ h1)
        · exact Or.inr h2

theorem reconcileChangesOnMain_latestLt {cfg : Cfg} {d : Dag} {ms : MachineState}
    (h : ∀ e ∈ ms.changes, e.latest < d.length) :
    ∀ e ∈ (reconcileChangesOnMain cfg d ms).changes, e.latest < d.length := by
  intro e he
  unfold reconcileChangesOnMain at he
  dsimp only at he
  rw [List.mem_map] at he
  rcases he with ⟨e0, he0, rfl⟩
  cases e0.closed with
  | none => exact h e0 he0
  | some r =>
    cases r with
    | landed => dsimp only; split <;> (split <;> exact h e0 he0)
    | closed => exact h e0 he0

theorem fullBasicInv_updMachine_dag {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    {d' : Dag} (hp : DagPrefix s.dag d') (hwf' : DagWf d') (hrt' : RevertTargetsLt d')
    {m : MachineId} {ms' : MachineState}
    (hmain : ms'.main < d'.length)
    (hls : ∀ sh, ms'.sync.lastShared = some sh → sh < d'.length)
    (hpm : ∀ mc, ms'.sync.pendingMerge = some mc → mc < d'.length)
    (hkv : ∀ v ∈ ms'.knownVersions, v < d'.length)
    (hland : ms'.cachedLandings = computeLandings cfg.naiveDoubleLandRevert d' ms'.main ms'.knownVersions)
    (hcl : ∀ e ∈ ms'.changes, e.latest < d'.length) :
    FullBasicInv cfg { s with dag := d', machines := updMachine s.machines m ms' } where
  toBasicInv := basicInv_updMachine_dag hi.toBasicInv hp hwf' hrt' hmain hls hpm hkv hland
  changeLatestLt := fun x e he => by
    dsimp only at he ⊢
    by_cases hxm : x = m
    · subst hxm; simp at he; exact hcl e he
    · rw [updMachine_other hxm] at he
      exact Nat.lt_of_lt_of_le (hi.changeLatestLt x e he) hp.1

theorem doLocalPublish_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) (ch : ChangeId) (base : CommitId) (edits : List (FileId × Val)) :
    FullBasicInv cfg (doLocalPublish cfg s m ch base edits) := by
  unfold doLocalPublish
  dsimp only
  by_cases hanc : isAncestor s.dag base (s.machines m).main = true
  · simp only [hanc, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
    have hbaseLt : base < s.dag.length :=
      Nat.lt_of_le_of_lt (isAncestor_le hi.dagWf hanc) (hi.mainLt m)
    cases hfc : findChange (s.machines m).changes ch with
    | none =>
      dsimp only
      let node : CommitNode := { parents := [base], kind := .version ch 1 m, tree := applyEdits (treeOf s.dag base) edits }
      have hp := internCommit_prefix s.dag node
      have hwf' := internCommit_wf hi.dagWf (node := node) (fun p hpm => by simp only [node, List.mem_singleton] at hpm; subst hpm; exact hbaseLt)
      have hrt' := internCommit_revertTargets (node := node) hi.revertTargets (fun _ h => by cases h)
      exact fullBasicInv_updMachine_dag hi hp hwf' hrt'
        (Nat.lt_of_lt_of_le (hi.mainLt m) hp.1)
        (fun sh h => Nat.lt_of_lt_of_le (hi.lastSharedLt m sh h) hp.1)
        (fun mc h => Nat.lt_of_lt_of_le (hi.pendingMergeLt m mc h) hp.1)
        (fun v hv => by
          rcases mem_appendUnique hv with h1 | rfl
          · exact Nat.lt_of_lt_of_le (hi.knownVerLt m v h1) hp.1
          · exact internCommit_id_lt _ _)
        rfl
        (reconcileChangesOnMain_latestLt fun e he => by
          rcases mem_upsertChange he with h1 | rfl
          · exact Nat.lt_of_lt_of_le (hi.changeLatestLt m e h1) hp.1
          · exact internCommit_id_lt _ _)
    | some e =>
      dsimp only
      split
      · exact hi
      · let node : CommitNode := { parents := [base], kind := .version ch (e.nextVerSeq + 1) m, tree := applyEdits (treeOf s.dag base) edits }
        have hp := internCommit_prefix s.dag node
        have hwf' := internCommit_wf hi.dagWf (node := node) (fun p hpm => by simp only [node, List.mem_singleton] at hpm; subst hpm; exact hbaseLt)
        have hrt' := internCommit_revertTargets (node := node) hi.revertTargets (fun _ h => by cases h)
        exact fullBasicInv_updMachine_dag hi hp hwf' hrt'
          (Nat.lt_of_lt_of_le (hi.mainLt m) hp.1)
          (fun sh h => Nat.lt_of_lt_of_le (hi.lastSharedLt m sh h) hp.1)
          (fun mc h => Nat.lt_of_lt_of_le (hi.pendingMergeLt m mc h) hp.1)
          (fun v hv => by
            rcases mem_appendUnique hv with h1 | rfl
            · exact Nat.lt_of_lt_of_le (hi.knownVerLt m v h1) hp.1
            · exact internCommit_id_lt _ _)
          rfl
          (reconcileChangesOnMain_latestLt fun e' he' => by
            rcases mem_upsertChange he' with h1 | rfl
            · exact Nat.lt_of_lt_of_le (hi.changeLatestLt m e' h1) hp.1
            · exact internCommit_id_lt _ _)
  · have hf : isAncestor s.dag base (s.machines m).main = false := by
      cases h0 : isAncestor s.dag base (s.machines m).main <;> simp_all
    simp only [hf, Bool.not_false, ↓reduceIte]
    exact hi

theorem doLocalClose_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) (ch : ChangeId) (reason : CloseReason) :
    FullBasicInv cfg (doLocalClose cfg s m ch reason) := by
  unfold doLocalClose
  dsimp only
  cases hfc : findChange (s.machines m).changes ch with
  | none => exact hi
  | some e =>
    dsimp only
    split
    · exact hi
    · split
      · exact hi
      · have heMem : e ∈ (s.machines m).changes := List.mem_of_find?_eq_some hfc
        exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
          (hi.mainLt m) (hi.lastSharedLt m) (hi.pendingMergeLt m) (hi.knownVerLt m)
          (hi.landingsMatch m) (fun e' he' => by
            rcases mem_upsertChange he' with h1 | rfl
            · exact hi.changeLatestLt m e' h1
            · exact hi.changeLatestLt m e heMem)

theorem kernelLandVersion_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) (ver : CommitId) :
    FullBasicInv cfg (kernelLandVersion cfg s m ver) := by
  unfold kernelLandVersion
  dsimp only
  split
  · exact hi
  · cases commitVersionInfo s.dag ver with
    | none => exact hi
    | some info =>
      rcases info with ⟨ch, verSeq, owner, base⟩
      dsimp only
      cases findChange (s.machines m).changes ch with
      | none => exact hi
      | some e =>
        dsimp only
        split
        · exact hi
        · split
          · exact hi
          · split
            · exact hi
            · split
              · exact hi
              · cases merge3Tree (treeOf s.dag base) (treeOf s.dag ver) (treeOf s.dag (s.machines m).main) with
                | conflict _ =>
                  dsimp only
                  exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
                    (hi.mainLt m) (hi.lastSharedLt m) (hi.pendingMergeLt m) (hi.knownVerLt m)
                    (hi.landingsMatch m) (hi.changeLatestLt m)
                | ok mergedTree =>
                  dsimp only
                  split
                  · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
                      (hi.mainLt m) (hi.lastSharedLt m) (hi.pendingMergeLt m) (hi.knownVerLt m)
                      (hi.landingsMatch m) (hi.changeLatestLt m)
                  · let node : CommitNode :=
                      { parents := [(s.machines m).main], kind := .land ch ver m, tree := mergedTree }
                    have hp : DagPrefix s.dag (internCommit s.dag node).1 := internCommit_prefix _ _
                    have hwf' := internCommit_wf hi.dagWf (node := node) (fun p hpm => by simp only [node, List.mem_singleton] at hpm; subst hpm; exact hi.mainLt m)
                    have hrt' := internCommit_revertTargets (node := node) hi.revertTargets (fun _ h => by cases h)
                    exact fullBasicInv_updMachine_dag hi hp hwf' hrt'
                      (internCommit_id_lt _ _)
                      (fun sh h => Nat.lt_of_lt_of_le (hi.lastSharedLt m sh h) hp.1)
                      (fun mc h => Nat.lt_of_lt_of_le (hi.pendingMergeLt m mc h) hp.1)
                      (fun v hv => Nat.lt_of_lt_of_le (hi.knownVerLt m v hv) hp.1)
                      rfl
                      (reconcileChangesOnMain_latestLt (fun e he =>
                        Nat.lt_of_lt_of_le (hi.changeLatestLt m e he) hp.1))

theorem kernelRevertLanding_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) (landCommit : CommitId) (syncBy : Option MachineId) {s' : State}
    (hok : kernelRevertLanding cfg s m landCommit syncBy = .ok s') :
    FullBasicInv cfg s' := by
  unfold kernelRevertLanding at hok
  dsimp only at hok
  split at hok
  · split at hok; · cases hok
    split at hok; · cases hok
    split at hok; · cases hok
    split at hok; · cases hok
    rename_i ch ver lp _ _ _ hclive _ _ revertedTree _
    injection hok with heq; subst heq
    have hanc : isAncestor s.dag landCommit (s.machines m).main = true := by
      cases h0 : isAncestor s.dag landCommit (s.machines m).main
      · simp [isCommitLive, h0] at hclive
      · rfl
    have hlandLt : landCommit < s.dag.length :=
      Nat.lt_of_le_of_lt (isAncestor_le hi.dagWf hanc) (hi.mainLt m)
    let node : CommitNode :=
      { parents := [(s.machines m).main], kind := .revert landCommit syncBy, tree := revertedTree }
    have hp : DagPrefix s.dag (internCommit s.dag node).1 := internCommit_prefix _ _
    have hwf' : DagWf (internCommit s.dag node).1 :=
      internCommit_wf hi.dagWf (fun p hpm => by simp [node] at hpm; subst hpm; exact hi.mainLt m)
    have hrt' : RevertTargetsLt (internCommit s.dag node).1 :=
      internCommit_revertTargets hi.revertTargets (fun t ht => by
        simp [node] at ht; subst ht; exact hlandLt)
    exact fullBasicInv_updMachine_dag hi hp hwf' hrt'
      (internCommit_id_lt _ _)
      (fun sh h => Nat.lt_of_lt_of_le (hi.lastSharedLt m sh h) hp.1)
      (fun mc h => Nat.lt_of_lt_of_le (hi.pendingMergeLt m mc h) hp.1)
      (fun v hv => Nat.lt_of_lt_of_le (hi.knownVerLt m v hv) hp.1)
      rfl
      (reconcileChangesOnMain_latestLt (fun e he =>
        Nat.lt_of_lt_of_le (hi.changeLatestLt m e he) hp.1))
  · cases hok

theorem mem_rollbackTargets_lt {d : Dag} (hwf : DagWf d) {main target : CommitId}
    {kv : List CommitId} (hmain : main < d.length) {t : CommitId}
    (ht : t ∈ rollbackTargets d main kv target) : t < d.length := by
  unfold rollbackTargets at ht
  rw [List.mem_filter] at ht
  exact Nat.lt_of_le_of_lt (isAncestor_le hwf ((mem_reachSet hwf).mp ht.1)) hmain

theorem kernelRollback_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) (target : CommitId) (syncBy : Option MachineId) {s' : State}
    (hok : kernelRollback cfg s m target syncBy = .ok s') :
    FullBasicInv cfg s' := by
  unfold kernelRollback at hok
  dsimp only at hok
  split at hok; · cases hok
  split at hok; · cases hok
  split at hok; · cases hok
  injection hok with heq; subst heq
  let node : CommitNode :=
    { parents := [(s.machines m).main]
      kind := .rollback target (rollbackTargets s.dag (s.machines m).main (s.machines m).knownVersions target) syncBy
      tree := treeOf s.dag target }
  have hp : DagPrefix s.dag (internCommit s.dag node).1 := internCommit_prefix _ _
  have hwf' : DagWf (internCommit s.dag node).1 :=
    internCommit_wf hi.dagWf (fun p hpm => by simp [node] at hpm; subst hpm; exact hi.mainLt m)
  have hrt' : RevertTargetsLt (internCommit s.dag node).1 :=
    internCommit_revertTargets hi.revertTargets (fun t ht => by
      dsimp only [node] at ht
      exact mem_rollbackTargets_lt hi.dagWf (hi.mainLt m) ht)
  exact fullBasicInv_updMachine_dag hi hp hwf' hrt'
    (internCommit_id_lt _ _)
    (fun sh h => Nat.lt_of_lt_of_le (hi.lastSharedLt m sh h) hp.1)
    (fun mc h => Nat.lt_of_lt_of_le (hi.pendingMergeLt m mc h) hp.1)
    (fun v hv => Nat.lt_of_lt_of_le (hi.knownVerLt m v hv) hp.1)
    rfl
    (reconcileChangesOnMain_latestLt (fun e he =>
      Nat.lt_of_lt_of_le (hi.changeLatestLt m e he) hp.1))

theorem revertWithBlockers_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) (locals : List CommitId) (fuel : Nat) (target : CommitId) :
    FullBasicInv cfg (revertWithBlockers cfg s m locals fuel target) := by
  induction fuel generalizing target with
  | zero =>
    exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
      (hi.mainLt m) (hi.lastSharedLt m) (fun _ h => by cases h)
      (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)
  | succ k ih =>
    unfold revertWithBlockers
    cases hrev : kernelRevertLanding cfg s m target (some m) with
    | ok s' =>
      dsimp only
      have hi' := kernelRevertLanding_fullBasicInv hi m target (some m) hrev
      exact fullBasicInv_updMachine_dag hi' (DagPrefix.refl _) hi'.dagWf hi'.revertTargets
        (hi'.mainLt m) (hi'.lastSharedLt m) (fun _ h => by cases h)
        (hi'.knownVerLt m) (hi'.landingsMatch m) (hi'.changeLatestLt m)
    | preLandBlocked =>
      dsimp only
      exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
        (hi.mainLt m) (hi.lastSharedLt m) (fun _ h => by cases h)
        (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)
    | noop =>
      dsimp only
      exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
        (hi.mainLt m) (hi.lastSharedLt m) (fun _ h => by cases h)
        (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)
    | conflict _ =>
      dsimp only
      split
      · exact ih _
      · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
          (hi.mainLt m) (hi.lastSharedLt m) (fun _ h => by cases h)
          (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)

theorem rollbackLostRace_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) (sh mb : CommitId) (cfiles : List FileId) :
    FullBasicInv cfg (rollbackLostRace cfg s m sh mb cfiles) := by
  unfold rollbackLostRace
  dsimp only
  split
  · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
      (hi.mainLt m) (hi.lastSharedLt m) (fun _ h => by cases h)
      (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)
  · split
    · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
        (hi.mainLt m) (hi.lastSharedLt m) (fun _ h => by cases h)
        (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)
    · rename_i target _ _
      cases hrb : kernelRollback cfg s m target (some m) with
      | ok s' =>
        dsimp only
        have hi' := kernelRollback_fullBasicInv hi m target (some m) hrb
        exact fullBasicInv_updMachine_dag hi' (DagPrefix.refl _) hi'.dagWf hi'.revertTargets
          (hi'.mainLt m) (hi'.lastSharedLt m) (fun _ h => by cases h)
          (hi'.knownVerLt m) (hi'.landingsMatch m) (hi'.changeLatestLt m)
      | preLandBlocked =>
        dsimp only
        exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
          (hi.mainLt m) (hi.lastSharedLt m) (fun _ h => by cases h)
          (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)
      | noop =>
        dsimp only
        exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
          (hi.mainLt m) (hi.lastSharedLt m) (fun _ h => by cases h)
          (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)

theorem doLocalGitCommit_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) (tag : Nat) (edits : List (FileId × Val)) :
    FullBasicInv cfg (doLocalGitCommit cfg s m tag edits) := by
  unfold doLocalGitCommit
  dsimp only
  let node : CommitNode := { parents := [(s.machines m).main], kind := .git m tag none,
                             tree := applyEdits (treeOf s.dag (s.machines m).main) edits }
  have hp := internCommit_prefix s.dag node
  have hwf' := internCommit_wf hi.dagWf (node := node) (fun p hpm => by simp only [node, List.mem_singleton] at hpm; subst hpm; exact hi.mainLt m)
  have hrt' := internCommit_revertTargets (node := node) hi.revertTargets (fun _ h => by cases h)
  exact fullBasicInv_updMachine_dag hi hp hwf' hrt'
    (internCommit_id_lt _ _)
    (fun sh h => Nat.lt_of_lt_of_le (hi.lastSharedLt m sh h) hp.1)
    (fun mc h => Nat.lt_of_lt_of_le (hi.pendingMergeLt m mc h) hp.1)
    (fun v hv => Nat.lt_of_lt_of_le (hi.knownVerLt m v hv) hp.1)
    rfl
    (reconcileChangesOnMain_latestLt fun e he => Nat.lt_of_lt_of_le (hi.changeLatestLt m e he) hp.1)

theorem kernelAdvanceShared_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) (target : CommitId) (ht : target < s.dag.length) :
    FullBasicInv cfg (kernelAdvanceShared cfg s m target) := by
  unfold kernelAdvanceShared
  dsimp only
  split
  · exact hi
  · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
      ht (hi.lastSharedLt m) (hi.pendingMergeLt m)
      (hi.knownVerLt m) rfl
      (reconcileChangesOnMain_latestLt (hi.changeLatestLt m))

end Multi
