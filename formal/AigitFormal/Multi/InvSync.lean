import AigitFormal.Multi.InvStep

/-!
# Multi-machine protocol: sync and fault step preservation (`step_fullBasicInv`, `reach_basicInv`)

Proves `FullBasicInv` preservation for every sync micro-step and fault action, and concludes
`reach_fullBasicInv`, `reach_basicInv`, and `run_dagPrefix`.
-/

namespace Multi

private theorem rebuildMachineVersionRefs_lt {d : Dag} {m : MachineId} {ms : MachineState}
    {existing : List VersionRef}
    (hex : ∀ vr ∈ existing, vr.ver < d.length)
    (hkv : ∀ v ∈ ms.knownVersions, v < d.length)
    (hch : ∀ e ∈ ms.changes, e.owner == m → e.closed.isNone → e.latest < d.length) :
    ∀ vr ∈ rebuildMachineVersionRefs d m ms existing, vr.ver < d.length := by
  unfold rebuildMachineVersionRefs
  have hfold : ∀ (xs acc : List VersionRef),
      (∀ vr ∈ acc, vr.ver < d.length) →
      (∀ vr ∈ xs, vr.ver < d.length) →
      ∀ vr ∈ xs.foldl appendUnique acc, vr.ver < d.length := by
    intro xs
    induction xs with
    | nil => intro acc hacc _ vr hvr; exact hacc vr hvr
    | cons x rest ih =>
      intro acc hacc hxs vr hvr
      simp only [List.foldl_cons] at hvr
      refine ih _ ?_ (fun y hy => hxs y (List.Mem.tail _ hy)) vr hvr
      intro y hy
      rcases mem_appendUnique hy with h1 | h2
      · exact hacc y h1
      · rw [h2]; exact hxs x (List.Mem.head _)
  apply hfold
  · intro vr hvr
    rw [List.mem_filter] at hvr
    exact hex vr hvr.1
  · intro vr hvr
    rw [List.mem_append] at hvr
    rcases hvr with hopen | hland
    · rw [List.mem_filterMap] at hopen
      rcases hopen with ⟨e, he, hres⟩
      split at hres
      · simp at hres; subst hres
        rename_i hcond
        simp only [Bool.and_eq_true] at hcond
        exact hch e he hcond.1 hcond.2
      · cases hres
    · rw [List.mem_filterMap] at hland
      rcases hland with ⟨v, hv, hres⟩
      cases hinfo : commitVersionInfo d v with
      | none => rw [hinfo] at hres; cases hres
      | some info =>
        rcases info with ⟨ch, seq, owner, base⟩
        rw [hinfo] at hres
        dsimp only at hres
        split at hres
        · injection hres with heq; subst heq; exact hkv v hv
        · cases hres

private theorem receiveOneVersion_fullPreserves {cfg : Cfg} {d : Dag} {m : MachineId}
    {ms : MachineState} {ver : CommitId} {fl : Bool}
    (hver : ver < d.length)
    (hkv : ∀ v ∈ ms.knownVersions, v < d.length)
    (hland : ms.cachedLandings = computeLandings cfg.naiveDoubleLandRevert d ms.main ms.knownVersions)
    (hcl : ∀ e ∈ ms.changes, e.latest < d.length) :
    (receiveOneVersion cfg d m ms ver fl).main = ms.main ∧
    (receiveOneVersion cfg d m ms ver fl).sync = ms.sync ∧
    (∀ v ∈ (receiveOneVersion cfg d m ms ver fl).knownVersions, v < d.length) ∧
    (receiveOneVersion cfg d m ms ver fl).cachedLandings =
      computeLandings cfg.naiveDoubleLandRevert d
        (receiveOneVersion cfg d m ms ver fl).main
        (receiveOneVersion cfg d m ms ver fl).knownVersions ∧
    (∀ e ∈ (receiveOneVersion cfg d m ms ver fl).changes, e.latest < d.length) := by
  have hbasic := receiveOneVersion_preserves (cfg := cfg) (m := m) (fl := fl) hver hkv hland
  refine ⟨hbasic.1, hbasic.2.1, hbasic.2.2.1, hbasic.2.2.2, ?_⟩
  unfold receiveOneVersion
  dsimp only
  split
  · exact hcl
  · split
    · exact hcl
    · split
      · split
        · split
          · exact hcl
          · exact reconcileChangesOnMain_latestLt hcl
        · split
          · exact hcl
          · split
            · exact hcl
            · exact reconcileChangesOnMain_latestLt fun e he => by
                rcases mem_upsertChange he with h1 | rfl
                · exact hcl e h1
                · exact hver
      · exact reconcileChangesOnMain_latestLt fun e he => by
          rcases mem_upsertChange he with h1 | rfl
          · exact hcl e h1
          · exact hver

theorem doSyncComputeMerge_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) : FullBasicInv cfg (doSyncComputeMerge cfg s m) := by
  unfold doSyncComputeMerge
  dsimp only
  split
  · exact hi
  · cases hls : (s.machines m).sync.lastShared with
    | none =>
      exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
        (hi.mainLt m) (fun _ h => by cases h)
        (fun mc h => by simp at h; subst h; exact hi.mainLt m)
        (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)
    | some sh =>
      have hshLt : sh < s.dag.length := hi.lastSharedLt m sh hls
      have hls' : ∀ s0, some sh = some s0 → s0 < s.dag.length := fun s0 h => by
        injection h with heq; subst heq; exact hshLt
      dsimp only
      split
      · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
          (hi.mainLt m) hls' (fun _ h => by cases h)
          (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)
      · split
        · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
            (hi.mainLt m) hls'
            (fun mc h => by simp at h; subst h; exact hi.mainLt m)
            (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)
        · split
          · split
            · let node : CommitNode := { parents := [(s.machines m).main, sh], kind := .merge m, tree := treeOf s.dag sh }
              have hp := internCommit_prefix s.dag node
              have hwf' := internCommit_wf hi.dagWf (node := node) (fun p hpm => by
                simp only [node, List.mem_cons, List.not_mem_nil, or_false] at hpm
                rcases hpm with rfl | rfl
                · exact hi.mainLt m
                · exact hshLt)
              have hrt' := internCommit_revertTargets (node := node) hi.revertTargets (fun _ h => by cases h)
              exact fullBasicInv_updMachine_dag hi hp hwf' hrt'
                (Nat.lt_of_lt_of_le (hi.mainLt m) hp.1)
                (fun s0 h => Nat.lt_of_lt_of_le (hls' s0 h) hp.1)
                (fun mc h => by simp at h; subst h; exact internCommit_id_lt _ _)
                (fun v hv => Nat.lt_of_lt_of_le (hi.knownVerLt m v hv) hp.1)
                (by rw [computeLandings_prefix hi.dagWf hi.revertTargets hp _ (hi.mainLt m) (hi.knownVerLt m)]
                    exact hi.landingsMatch m)
                (fun e he => Nat.lt_of_lt_of_le (hi.changeLatestLt m e he) hp.1)
            · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
                (hi.mainLt m) hls' (fun _ h => by cases h)
                (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)
          · cases merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
                (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
            | ok mergedTree =>
              dsimp only
              let ps := if cfg.keepOwnFirstParent then [(s.machines m).main, sh] else [sh, (s.machines m).main]
              let node : CommitNode := { parents := ps, kind := .merge m, tree := mergedTree }
              have hp := internCommit_prefix s.dag node
              have hwf' := internCommit_wf hi.dagWf (node := node) (fun p hpm => by
                dsimp only [node, ps] at hpm
                cases hkp : cfg.keepOwnFirstParent
                · simp only [hkp, Bool.false_eq_true, ↓reduceIte, List.mem_cons, List.not_mem_nil, or_false] at hpm
                  rcases hpm with rfl | rfl
                  · exact hshLt
                  · exact hi.mainLt m
                · simp only [hkp, ↓reduceIte, List.mem_cons, List.not_mem_nil, or_false] at hpm
                  rcases hpm with rfl | rfl
                  · exact hi.mainLt m
                  · exact hshLt)
              have hrt' := internCommit_revertTargets (node := node) hi.revertTargets (fun _ h => by cases h)
              split
              · exact fullBasicInv_updMachine_dag hi hp hwf' hrt'
                  (internCommit_id_lt _ _)
                  (fun s0 h => Nat.lt_of_lt_of_le (hls' s0 h) hp.1)
                  (fun mc h => by
                    dsimp only [reconcileChangesOnMain] at h
                    simp only [Option.some.injEq] at h; subst h; exact internCommit_id_lt _ _)
                  (fun v hv => Nat.lt_of_lt_of_le (hi.knownVerLt m v hv) hp.1)
                  rfl
                  (reconcileChangesOnMain_latestLt fun e he => Nat.lt_of_lt_of_le (hi.changeLatestLt m e he) hp.1)
              · exact fullBasicInv_updMachine_dag hi hp hwf' hrt'
                  (Nat.lt_of_lt_of_le (hi.mainLt m) hp.1)
                  (fun s0 h => Nat.lt_of_lt_of_le (hls' s0 h) hp.1)
                  (fun mc h => by simp at h; subst h; exact internCommit_id_lt _ _)
                  (fun v hv => Nat.lt_of_lt_of_le (hi.knownVerLt m v hv) hp.1)
                  (by rw [computeLandings_prefix hi.dagWf hi.revertTargets hp _ (hi.mainLt m) (hi.knownVerLt m)]
                      exact hi.landingsMatch m)
                  (fun e he => Nat.lt_of_lt_of_le (hi.changeLatestLt m e he) hp.1)
            | conflict _ =>
              dsimp only
              split
              · exact revertWithBlockers_fullBasicInv hi m _ _ _
              · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
                  (hi.mainLt m) hls' (fun _ h => by cases h)
                  (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)

theorem doSyncPush_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) (la : Bool) : FullBasicInv cfg (doSyncPush cfg s m la) := by
  unfold doSyncPush
  dsimp only
  split
  · exact hi
  · split
    · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
        (hi.mainLt m) (hi.lastSharedLt m) (hi.pendingMergeLt m) (hi.knownVerLt m)
        (hi.landingsMatch m) (hi.changeLatestLt m)
    · let pushTarget? : Option CommitId :=
        match (s.machines m).sync.pendingMerge with
        | some mc => some mc
        | none =>
          match (s.machines m).sync.lastShared with
          | none => some (s.machines m).main
          | some sh => if isAncestor s.dag sh (s.machines m).main && (s.machines m).main != sh
                       then some (s.machines m).main else none
      have hptLt : ∀ t, pushTarget? = some t → t < s.dag.length := by
        intro t ht
        dsimp only [pushTarget?] at ht
        cases hpm : (s.machines m).sync.pendingMerge with
        | some mc => rw [hpm] at ht; simp at ht; subst ht; exact hi.pendingMergeLt m mc hpm
        | none =>
          rw [hpm] at ht
          cases hls : (s.machines m).sync.lastShared with
          | none => rw [hls] at ht; simp at ht; subst ht; exact hi.mainLt m
          | some sh =>
            rw [hls] at ht; dsimp only at ht
            split at ht
            · simp at ht; subst ht; exact hi.mainLt m
            · cases ht
      have hpair :
          let p := match pushTarget? with
            | none => (s.remote.shared, (s.machines m).sync.lastShared)
            | some t =>
              if (match s.remote.shared with | none => true | some cur => isAncestor s.dag cur t) then
                (some t, if la then none else some t)
              else (s.remote.shared, (s.machines m).sync.lastShared)
          (∀ sh, p.1 = some sh → sh < s.dag.length) ∧
          (∀ sh, p.2 = some sh → sh < s.dag.length) := by
        cases hpt : pushTarget? with
        | none => exact ⟨hi.sharedLt, hi.lastSharedLt m⟩
        | some t =>
          dsimp only
          by_cases hok : (match s.remote.shared with | none => true | some cur => isAncestor s.dag cur t) = true
          · simp only [hok, ↓reduceIte]
            refine ⟨fun sh h => by simp at h; subst h; exact hptLt t hpt, fun sh h => ?_⟩
            cases la with
            | true => simp at h
            | false => simp at h; subst h; exact hptLt t hpt
          · simp only [hok]
            exact ⟨hi.sharedLt, hi.lastSharedLt m⟩
      refine {
        dagWf := hi.dagWf
        revertTargets := hi.revertTargets
        sharedLt := hpair.1
        mainLt := fun x => by
          dsimp only; by_cases hxm : x = m
          · subst hxm; simp [hi.mainLt x]
          · rw [updMachine_other hxm]; exact hi.mainLt x
        lastSharedLt := fun x sh hsh => by
          dsimp only at hsh ⊢; by_cases hxm : x = m
          · subst hxm; rw [updMachine_same] at hsh; exact hpair.2 sh hsh
          · rw [updMachine_other hxm] at hsh; exact hi.lastSharedLt x sh hsh
        pendingMergeLt := fun x mc hmc => by
          dsimp only at hmc ⊢; by_cases hxm : x = m
          · subst hxm; rw [updMachine_same] at hmc; cases hmc
          · rw [updMachine_other hxm] at hmc; exact hi.pendingMergeLt x mc hmc
        knownVerLt := fun x v hv => by
          dsimp only at hv ⊢; by_cases hxm : x = m
          · subst hxm; rw [updMachine_same] at hv; exact hi.knownVerLt x v hv
          · rw [updMachine_other hxm] at hv; exact hi.knownVerLt x v hv
        vrefsLt := rebuildMachineVersionRefs_lt hi.vrefsLt (hi.knownVerLt m)
          (fun e he _ _ => hi.changeLatestLt m e he)
        landingsMatch := fun x => by
          dsimp only; by_cases hxm : x = m
          · subst hxm; rw [updMachine_same]; exact hi.landingsMatch x
          · rw [updMachine_other hxm]; exact hi.landingsMatch x
        changeLatestLt := fun x e he => by
          dsimp only at he ⊢; by_cases hxm : x = m
          · subst hxm; rw [updMachine_same] at he; exact hi.changeLatestLt x e he
          · rw [updMachine_other hxm] at he; exact hi.changeLatestLt x e he
      }

theorem doSyncReceiveVersions_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) : FullBasicInv cfg (doSyncReceiveVersions cfg s m) := by
  unfold doSyncReceiveVersions
  dsimp only
  split
  · exact hi
  · let P (acc : MachineState) : Prop :=
      acc.main < s.dag.length ∧
      (∀ sh, acc.sync.lastShared = some sh → sh < s.dag.length) ∧
      (∀ mc, acc.sync.pendingMerge = some mc → mc < s.dag.length) ∧
      (∀ v ∈ acc.knownVersions, v < s.dag.length) ∧
      acc.cachedLandings = computeLandings cfg.naiveDoubleLandRevert s.dag acc.main acc.knownVersions ∧
      (∀ e ∈ acc.changes, e.latest < s.dag.length)
    have hstep1 : ∀ (ps : List (MachineId × RemoteSheet)) (acc : MachineState), P acc →
        P (ps.foldl (fun acc (other, rs) =>
          if other == m then acc
          else match rs with
            | .forgotten => acc
            | .active sheet =>
              sheet.entries.foldl (fun acc2 (_, se) =>
                match se with
                | .latest ver => if ver < s.dag.length then receiveOneVersion cfg s.dag m acc2 ver false else acc2
                | .landing _ => acc2) acc) acc) := by
      intro ps
      induction ps with
      | nil => intro acc h; exact h
      | cons p rest ih =>
        intro acc h
        rcases p with ⟨other, rs⟩
        simp only [List.foldl_cons]
        apply ih
        split
        · exact h
        · cases rs with
          | forgotten => exact h
          | active sheet =>
            have hinner : ∀ (es : List (ChangeId × SheetEntry)) (a0 : MachineState), P a0 →
                P (es.foldl (fun acc2 (_, se) =>
                  match se with
                  | .latest ver => if ver < s.dag.length then receiveOneVersion cfg s.dag m acc2 ver false else acc2
                  | .landing _ => acc2) a0) := by
              intro es
              induction es with
              | nil => intro a0 h0; exact h0
              | cons ent erest ih2 =>
                intro a0 h0
                rcases ent with ⟨cid, se⟩
                simp only [List.foldl_cons]
                apply ih2
                cases se with
                | landing _ => exact h0
                | latest ver =>
                  dsimp only
                  by_cases hvlt : ver < s.dag.length
                  · simp only [hvlt, ↓reduceIte]
                    have hp := receiveOneVersion_fullPreserves (cfg := cfg) (m := m) (fl := false)
                      hvlt h0.2.2.2.1 h0.2.2.2.2.1 h0.2.2.2.2.2
                    exact ⟨hp.1 ▸ h0.1, hp.2.1 ▸ h0.2.1, hp.2.1 ▸ h0.2.2.1,
                           hp.2.2.1, hp.2.2.2.1, hp.2.2.2.2⟩
                  · simp only [hvlt, ↓reduceIte]; exact h0
            exact hinner sheet.entries acc h
    have hstep2 : ∀ (vrs : List VersionRef) (acc : MachineState),
        (∀ vr ∈ vrs, vr.ver < s.dag.length) → P acc →
        P (vrs.foldl (fun acc vr =>
          if vr.owner == m then acc
          else if !(landingCommitsFor s.dag acc.main vr.ver).isEmpty then
            receiveOneVersion cfg s.dag m acc vr.ver true
          else acc) acc) := by
      intro vrs
      induction vrs with
      | nil => intro acc _ h; exact h
      | cons vr rest ih =>
        intro acc hvrs h
        simp only [List.foldl_cons]
        apply ih _ (fun x hx => hvrs x (List.Mem.tail _ hx))
        split
        · exact h
        · split
          · have hp := receiveOneVersion_fullPreserves (cfg := cfg) (m := m) (fl := true)
              (hvrs vr (List.Mem.head _)) h.2.2.2.1 h.2.2.2.2.1 h.2.2.2.2.2
            exact ⟨hp.1 ▸ h.1, hp.2.1 ▸ h.2.1, hp.2.1 ▸ h.2.2.1,
                   hp.2.2.1, hp.2.2.2.1, hp.2.2.2.2⟩
          · exact h
    have hm0 : P (s.machines m) :=
      ⟨hi.mainLt m, hi.lastSharedLt m, hi.pendingMergeLt m,
       hi.knownVerLt m, hi.landingsMatch m, hi.changeLatestLt m⟩
    have hm1 := hstep1 (s.machines m).sync.pulledSheets (s.machines m) hm0
    have hm2 := hstep2 s.remote.versionRefs _ hi.vrefsLt hm1
    exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
      hm2.1 hm2.2.1 hm2.2.2.1 hm2.2.2.2.1 hm2.2.2.2.2.1 hm2.2.2.2.2.2

theorem closeOneChange_latest (cfg : Cfg) (s : State) (m : MachineId)
    (ms : MachineState) (e : ChangeEntry) :
    (closeOneChange cfg s m ms e).latest = e.latest := by
  unfold closeOneChange
  dsimp only
  split
  · rfl
  · split
    · split <;> rfl
    · split
      · rfl
      · rfl
      · split
        · rfl
        · split
          · rfl
          · split <;> rfl
        · split
          · rfl
          · split <;> (split; { rfl }; split; { rfl }; split <;> rfl)

theorem doSyncCloseRemote_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) : FullBasicInv cfg (doSyncCloseRemote cfg s m) := by
  unfold doSyncCloseRemote
  dsimp only
  split
  · exact hi
  · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
      (hi.mainLt m) (hi.lastSharedLt m) (hi.pendingMergeLt m) (hi.knownVerLt m)
      (hi.landingsMatch m) (fun e he => by
        rw [List.mem_map] at he
        rcases he with ⟨e0, he0, rfl⟩
        rw [closeOneChange_latest]
        exact hi.changeLatestLt m e0 he0)

theorem doSyncReenqueueReverted_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) : FullBasicInv cfg (doSyncReenqueueReverted cfg s m) := by
  unfold doSyncReenqueueReverted
  dsimp only
  split
  · exact hi
  · generalize pendingSyncReverts cfg.ignoreSyncOwner (!cfg.reenqueueBeforeShared)
      s.dag (s.machines m).sync.lastShared (s.machines m).main m = revs
    have hfold : ∀ (rs : List (CommitId × CommitId × CommitId × CommitId)) (acc : State),
        FullBasicInv cfg acc →
        FullBasicInv cfg (rs.foldl (fun acc (_, targetL, ver, entryC) =>
          let mcur := acc.machines m
          let alreadyLive := match commitLanding acc.dag targetL with
            | some (ch, _) => liveVersion cfg.naiveDoubleLandRevert acc.dag mcur.main ch ver
            | none         => false
          let alreadyAsked :=
            if cfg.dedupOnlySameMain then false
            else mcur.reqLog.any (fun r => r.ver == ver && isAncestor acc.dag entryC r.mainAt)
          if alreadyLive || alreadyAsked then acc
          else kernelLandVersion cfg acc m ver) acc) := by
      intro rs
      induction rs with
      | nil => intro acc hacc; exact hacc
      | cons r rest ih =>
        intro acc hacc
        simp only [List.foldl_cons]
        apply ih
        by_cases hcond : ((match commitLanding acc.dag r.2.1 with
          | some (ch, _) => liveVersion cfg.naiveDoubleLandRevert acc.dag (acc.machines m).main ch r.2.2.1
          | none => false) ||
          if cfg.dedupOnlySameMain then false
          else (acc.machines m).reqLog.any (fun r_1 => r_1.ver == r.2.2.1 && isAncestor acc.dag r.2.2.2 r_1.mainAt)) = true
        · simp only [hcond, ↓reduceIte]; exact hacc
        · simp only [hcond]; exact kernelLandVersion_fullBasicInv hacc m r.2.2.1
    exact hfold revs s hi

theorem doRemoteDirectCommit_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (p : CommitId) (tag : Nat) (edits : List (FileId × Val)) (frg : Option ForgedTrailer) :
    FullBasicInv cfg (doRemoteDirectCommit s p tag edits frg) := by
  unfold doRemoteDirectCommit
  dsimp only
  split
  · rename_i hcond
    unfold remoteDirectOk at hcond
    dsimp only at hcond
    rw [Bool.and_eq_true, Bool.and_eq_true] at hcond
    have hpLt : p < s.dag.length := of_decide_eq_true hcond.1.1
    have hfrgLt : ∀ t, frg = some (.revert t) → t < s.dag.length := by
      intro t ht; rw [ht] at hcond; exact of_decide_eq_true hcond.2
    let node : CommitNode := { parents := [p], kind := .git 999 tag frg, tree := applyEdits (treeOf s.dag p) edits }
    have hp := internCommit_prefix s.dag node
    have hwf' := internCommit_wf hi.dagWf (node := node) (fun x hx => by
      simp only [node, List.mem_singleton] at hx; subst hx; exact hpLt)
    have hrt' := internCommit_revertTargets (node := node) hi.revertTargets (fun t ht => by
      dsimp only [node] at ht
      cases frg with
      | none => cases ht
      | some f => cases f with
        | land _ _ => cases ht
        | revert t0 => simp at ht; subst ht; exact hfrgLt t0 rfl)
    exact {
      dagWf := hwf'
      revertTargets := hrt'
      sharedLt := fun sh h => by simp at h; subst h; exact internCommit_id_lt _ _
      mainLt := fun x => Nat.lt_of_lt_of_le (hi.mainLt x) hp.1
      lastSharedLt := fun x s0 h => Nat.lt_of_lt_of_le (hi.lastSharedLt x s0 h) hp.1
      pendingMergeLt := fun x mc h => Nat.lt_of_lt_of_le (hi.pendingMergeLt x mc h) hp.1
      knownVerLt := fun x v hv => Nat.lt_of_lt_of_le (hi.knownVerLt x v hv) hp.1
      vrefsLt := fun vr h => Nat.lt_of_lt_of_le (hi.vrefsLt vr h) hp.1
      landingsMatch := fun x => by
        rw [computeLandings_prefix hi.dagWf hi.revertTargets hp _ (hi.mainLt x) (hi.knownVerLt x)]
        exact hi.landingsMatch x
      changeLatestLt := fun x e he => Nat.lt_of_lt_of_le (hi.changeLatestLt x e he) hp.1
    }
  · exact hi

/-- Every step preserves `FullBasicInv cfg` (and hence `BasicInv cfg`) unconditionally. -/
theorem step_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s) (a : Act) :
    FullBasicInv cfg (step cfg s a) := by
  cases a with
  | localPublish m ch base edits => exact doLocalPublish_fullBasicInv hi m ch base edits
  | localClose m ch => exact doLocalClose_fullBasicInv hi m ch
  | localLand m ver => exact kernelLandVersion_fullBasicInv hi m ver
  | localRevert m lc => exact kernelRevertLanding_fullBasicInv hi m lc none
  | localGitCommit m tag edits => exact doLocalGitCommit_fullBasicInv hi m tag edits
  | syncAsk m =>
    dsimp only [step, doSyncAsk]; split
    · exact hi
    · split
      · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
          (hi.mainLt m) (hi.lastSharedLt m) (hi.pendingMergeLt m) (hi.knownVerLt m)
          (hi.landingsMatch m) (hi.changeLatestLt m)
      · exact hi
  | syncPull m =>
    dsimp only [step, doSyncPull]; split
    · exact hi
    · split
      · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
          (hi.mainLt m) (hi.lastSharedLt m) (hi.pendingMergeLt m) (hi.knownVerLt m)
          (hi.landingsMatch m) (hi.changeLatestLt m)
      · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
          (hi.mainLt m) (fun sh h => hi.sharedLt sh h)
          (fun mc h => by
            dsimp only at h
            split at h
            · cases h
            · exact hi.pendingMergeLt m mc h)
          (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)
  | syncComputeMerge m => exact doSyncComputeMerge_fullBasicInv hi m
  | syncPush m la => exact doSyncPush_fullBasicInv hi m la
  | syncAdvanceLocal m =>
    dsimp only [step, doSyncAdvanceLocal]; split
    · exact hi
    · cases hls : (s.machines m).sync.lastShared with
      | none => exact hi
      | some sh =>
        dsimp only; split
        · exact hi
        · exact kernelAdvanceShared_fullBasicInv hi m sh (hi.lastSharedLt m sh hls)
  | syncReceiveVersions m => exact doSyncReceiveVersions_fullBasicInv hi m
  | syncCloseRemote m => exact doSyncCloseRemote_fullBasicInv hi m
  | syncReenqueueReverted m => exact doSyncReenqueueReverted_fullBasicInv hi m
  | killSync m =>
    exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
      (hi.mainLt m) (fun _ h => by cases h) (fun _ h => by cases h)
      (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)
  | setOnline m on =>
    exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
      (hi.mainLt m) (hi.lastSharedLt m) (hi.pendingMergeLt m)
      (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)
  | resetRemote =>
    exact { toBasicInv := { hi.toBasicInv with sharedLt := fun _ h => by cases h
                                               vrefsLt := fun _ h => by cases h }
            changeLatestLt := hi.changeLatestLt }
  | forcePushRemote target =>
    dsimp only [step, doForcePushRemote]; split
    · rename_i hlt
      exact { toBasicInv := { hi.toBasicInv with sharedLt := fun sh h => by simp at h; subst h; exact hlt }
              changeLatestLt := hi.changeLatestLt }
    · exact hi
  | remoteDirectCommit p tag edits frg => exact doRemoteDirectCommit_fullBasicInv hi p tag edits frg
  | forgetMachine target =>
    refine { toBasicInv := { hi.toBasicInv with vrefsLt := fun vr h => ?_ }
             changeLatestLt := hi.changeLatestLt }
    dsimp only [step, doForgetMachine] at h
    rw [List.mem_filter] at h
    exact hi.vrefsLt vr h.1
  | deliverStaleSheet m other sh =>
    dsimp only [step, doDeliverStaleSheet]; split
    · exact hi
    · exact fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
        (hi.mainLt m) (hi.lastSharedLt m) (hi.pendingMergeLt m)
        (hi.knownVerLt m) (hi.landingsMatch m) (hi.changeLatestLt m)

/-- Every reachable state under ANY `cfg` and ANY action filter satisfies `FullBasicInv cfg`. -/
theorem reach_fullBasicInv {cfg : Cfg} {allowed : Act → Prop} {s : State}
    (hr : Reach cfg allowed s) : FullBasicInv cfg s := by
  induction hr with
  | init => exact initState_fullBasicInv cfg
  | step a _ _ ih => exact step_fullBasicInv ih a

theorem reach_basicInv {cfg : Cfg} {allowed : Act → Prop} {s : State}
    (hr : Reach cfg allowed s) : BasicInv cfg s :=
  (reach_fullBasicInv hr).toBasicInv

theorem run_dagPrefix (cfg : Cfg) (s : State) (acts : List Act) :
    DagPrefix s.dag (run cfg s acts).dag := by
  induction acts generalizing s with
  | nil => exact DagPrefix.refl _
  | cons a rest ih =>
    exact DagPrefix.trans (step_dagPrefix cfg s a) (ih (step cfg s a))

end Multi
