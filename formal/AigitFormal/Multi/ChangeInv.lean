import AigitFormal.Multi.InvSync

/-!
# Multi-machine protocol: Change-list uniqueness invariant (`changesUnique`)

Proves unconditionally that on EVERY reachable state (any `cfg`, any `allowed`), every machine's
`changes` list has pairwise distinct `ChangeId`s (`reach_changesUnique`). This eliminates the
unproven `huniqOw` assumption in `OwnerLive.lean` (F-16).
-/

namespace Multi

def changesUnique (cs : List ChangeEntry) : Prop :=
  List.Pairwise (fun a b => a.id ≠ b.id) cs

theorem upsertChange_unique {cs : List ChangeEntry} (hu : changesUnique cs) (entry : ChangeEntry) :
    changesUnique (upsertChange cs entry) := by
  induction cs with
  | nil => exact List.pairwise_singleton _ _
  | cons x rest ih =>
    unfold upsertChange
    rcases List.pairwise_cons.mp hu with ⟨hhead, htail⟩
    by_cases hxe : (x.id == entry.id) = true
    · simp only [hxe, ↓reduceIte]
      have hxeq : x.id = entry.id := beq_iff_eq.mp hxe
      exact List.pairwise_cons.mpr ⟨fun y hy => hxeq ▸ hhead y hy, htail⟩
    · simp only [hxe, Bool.false_eq_true, ↓reduceIte]
      have hxne : x.id ≠ entry.id := fun h => hxe (beq_iff_eq.mpr h)
      refine List.pairwise_cons.mpr ⟨fun y hy => ?_, ih htail⟩
      rcases mem_upsertChange hy with h1 | rfl
      · exact hhead y h1
      · exact hxne

theorem map_changesUnique {cs : List ChangeEntry} (hu : changesUnique cs)
    {f : ChangeEntry → ChangeEntry} (hid : ∀ e, (f e).id = e.id) :
    changesUnique (cs.map f) := by
  induction cs with
  | nil => exact List.Pairwise.nil
  | cons x rest ih =>
    rcases List.pairwise_cons.mp hu with ⟨hhead, htail⟩
    refine List.pairwise_cons.mpr ⟨fun y hy => ?_, ih htail⟩
    rw [List.mem_map] at hy; rcases hy with ⟨z, hz, rfl⟩
    rw [hid x, hid z]; exact hhead z hz

theorem reconcileChangesOnMain_unique (cfg : Cfg) (d : Dag) {ms : MachineState}
    (hu : changesUnique ms.changes) : changesUnique (reconcileChangesOnMain cfg d ms).changes := by
  unfold reconcileChangesOnMain; dsimp only
  apply map_changesUnique hu
  intro e; cases e.closed with
  | none => rfl
  | some r =>
    cases r with
    | closed => rfl
    | landed => dsimp only; split <;> (split <;> rfl)

private theorem ite_id {b : Bool} {e1 e2 : ChangeEntry} {cid : ChangeId}
    (h1 : e1.id = cid) (h2 : e2.id = cid) : (if b then e1 else e2).id = cid := by
  cases b <;> assumption

theorem closeOneChange_id (cfg : Cfg) (s : State) (m : MachineId)
    (ms : MachineState) (e : ChangeEntry) :
    (closeOneChange cfg s m ms e).id = e.id := by
  unfold closeOneChange; dsimp only
  refine ite_id rfl (ite_id (ite_id rfl rfl) ?_)
  cases findRemoteSheet ms.seenSheets e.owner; · rfl
  cases findRemoteSheet ms.acceptedSheets e.owner; · rfl
  rename_i rs; cases rs with
  | forgotten _ => rfl
  | active _ =>
    dsimp only
    exact ite_id rfl (ite_id (ite_id rfl (ite_id rfl rfl)) (ite_id rfl
      (ite_id (ite_id rfl rfl) (ite_id rfl (ite_id rfl (ite_id rfl
        (ite_id rfl (ite_id rfl (ite_id rfl rfl)))))))))

private theorem receiveOneVersion_unique {cfg : Cfg} {d : Dag} {m : MachineId}
    {ms : MachineState} {ver : CommitId} {fl : Bool}
    (hu : changesUnique ms.changes) :
    changesUnique (receiveOneVersion cfg d m ms ver fl).changes := by
  unfold receiveOneVersion; dsimp only
  cases commitVersionInfo d ver with
  | none => exact hu
  | some info =>
    dsimp only
    split
    · exact hu
    · cases findChange ms.changes info.1 with
      | none => exact reconcileChangesOnMain_unique cfg d (upsertChange_unique hu _)
      | some _ =>
        dsimp only
        split
        · exact hu
        · split
          · split
            · exact hu
            · exact reconcileChangesOnMain_unique cfg d hu
          · split
            · exact hu
            · exact reconcileChangesOnMain_unique cfg d (upsertChange_unique hu _)

private theorem receiveLandedFromSheet_unique {cfg : Cfg} {d : Dag} {m : MachineId}
    {sheet : StatusSheet} {allowNew : Bool} {acc : MachineState}
    (hu : changesUnique acc.changes) :
    changesUnique (receiveLandedFromSheet cfg d m acc sheet allowNew).changes := by
  unfold receiveLandedFromSheet; generalize sheet.landed = les
  induction les generalizing acc with
  | nil => exact hu
  | cons le rest ih =>
    simp only [List.foldl_cons]; apply ih
    split
    · cases findChange acc.changes le.change <;> dsimp only <;>
        (split; exact receiveOneVersion_unique hu; exact hu)
    · exact hu

private theorem changesUnique_upd {s : State} (hu : ∀ x, changesUnique (s.machines x).changes)
    {m : MachineId} {ms' : MachineState} (hm : changesUnique ms'.changes) :
    ∀ x, changesUnique (updMachine s.machines m ms' x).changes := fun x => by
  by_cases hxm : x = m
  · subst hxm; rw [updMachine_same]; exact hm
  · rw [updMachine_other hxm]; exact hu x

private theorem kernelLandVersion_changesUnique {cfg : Cfg} {s : State}
    (hu : ∀ x, changesUnique (s.machines x).changes) (m : MachineId) (ver : CommitId) :
    ∀ x, changesUnique ((kernelLandVersion cfg s m ver).machines x).changes := by
  unfold kernelLandVersion; dsimp only
  split
  · exact hu
  · cases commitVersionInfo s.dag ver with
    | none => exact hu
    | some info =>
      dsimp only
      cases findChange (s.machines m).changes info.1 with
      | none => exact hu
      | some _ =>
        dsimp only
        split
        · exact hu
        · split
          · exact hu
          · split
            · exact hu
            · split
              · exact hu
              · cases merge3Tree (treeOf s.dag info.2.2.2) (treeOf s.dag ver) (treeOf s.dag (s.machines m).main) with
                | conflict _ => exact changesUnique_upd hu (hu m)
                | ok _ =>
                  dsimp only; split
                  · exact changesUnique_upd hu (hu m)
                  · exact changesUnique_upd hu (reconcileChangesOnMain_unique cfg _ (hu m))

private theorem kernelRevertLanding_changesUnique {cfg : Cfg} {s : State}
    (hu : ∀ x, changesUnique (s.machines x).changes) (m : MachineId) (lc : CommitId)
    (sb : Option MachineId) {s' : State} (hok : kernelRevertLanding cfg s m lc sb = .ok s') :
    ∀ x, changesUnique (s'.machines x).changes := by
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
          · injection hok with heq; subst heq
            exact changesUnique_upd hu (reconcileChangesOnMain_unique cfg _ (hu m))
  · cases hok

private theorem kernelRollback_changesUnique {cfg : Cfg} {s : State}
    (hu : ∀ x, changesUnique (s.machines x).changes) (m : MachineId) (target : CommitId)
    (sb : Option MachineId) {s' : State} (hok : kernelRollback cfg s m target sb = .ok s') :
    ∀ x, changesUnique (s'.machines x).changes := by
  unfold kernelRollback at hok; dsimp only at hok
  split at hok
  · cases hok
  · split at hok
    · cases hok
    · split at hok
      · cases hok
      · injection hok with heq; subst heq
        exact changesUnique_upd hu (reconcileChangesOnMain_unique cfg _ (hu m))

private theorem revertWithBlockers_changesUnique {cfg : Cfg} {s : State}
    (hu : ∀ x, changesUnique (s.machines x).changes) (m : MachineId) (locals : List CommitId) :
    ∀ fuel target x, changesUnique ((revertWithBlockers cfg s m locals fuel target).machines x).changes
  | 0, _, x => by unfold revertWithBlockers; dsimp only; apply changesUnique_upd hu; exact hu m
  | fuel + 1, target, x => by
    unfold revertWithBlockers; dsimp only
    cases h : kernelRevertLanding cfg s m target (some m) with
    | ok s' =>
      dsimp only
      have hu' := kernelRevertLanding_changesUnique hu m target (some m) h
      apply changesUnique_upd hu'; exact hu' m
    | preLandBlocked => dsimp only; apply changesUnique_upd hu; exact hu m
    | noop => dsimp only; apply changesUnique_upd hu; exact hu m
    | conflict _ =>
      dsimp only; split
      · exact revertWithBlockers_changesUnique hu m locals fuel _ x
      · apply changesUnique_upd hu; exact hu m

private theorem inspectSelfSheet_changes (cfg : Cfg) (s : State) (m : MachineId) (ms : MachineState) :
    (inspectSelfSheet cfg s m ms).1.changes = ms.changes := by
  unfold inspectSelfSheet; dsimp only
  cases findRemoteSheet s.remote.sheets m with
  | none => rfl
  | some rs => cases rs with | forgotten _ => rfl | active _ => dsimp only; split <;> rfl

theorem step_changesUnique {cfg : Cfg} {s : State}
    (hu : ∀ x, changesUnique (s.machines x).changes) (a : Act) :
    ∀ x, changesUnique ((step cfg s a).machines x).changes := by
  cases a with
  | localPublish m ch base edits =>
    unfold step doLocalPublish; dsimp only
    split
    · exact hu
    · cases findChange (s.machines m).changes ch with
      | none => exact changesUnique_upd hu (reconcileChangesOnMain_unique cfg _ (upsertChange_unique (hu m) _))
      | some _ =>
        dsimp only; split
        · exact hu
        · exact changesUnique_upd hu (reconcileChangesOnMain_unique cfg _ (upsertChange_unique (hu m) _))
  | localClose m ch reason =>
    unfold step doLocalClose; dsimp only
    cases findChange (s.machines m).changes ch with
    | none => exact hu
    | some _ =>
      dsimp only; split
      · exact hu
      · split
        · exact hu
        · exact changesUnique_upd hu (upsertChange_unique (hu m) _)
  | localLand m ver => exact kernelLandVersion_changesUnique hu m ver
  | localRevert m lc =>
    dsimp only [step]
    cases h : kernelRevertLanding cfg s m lc none with
    | ok s' => exact kernelRevertLanding_changesUnique hu m lc none h
    | _ => exact hu
  | localRollback m t =>
    dsimp only [step]
    cases h : kernelRollback cfg s m t none with
    | ok s' => exact kernelRollback_changesUnique hu m t none h
    | _ => exact hu
  | localGitCommit m tag edits =>
    exact changesUnique_upd hu (reconcileChangesOnMain_unique cfg _ (hu m))
  | syncAsk m =>
    unfold step doSyncAsk; dsimp only; split
    · exact hu
    · exact changesUnique_upd hu (inspectSelfSheet_changes cfg s m (s.machines m) ▸ hu m)
  | syncPull m =>
    unfold step doSyncPull; dsimp only; split
    · exact hu
    · split <;> exact changesUnique_upd hu (inspectSelfSheet_changes cfg s m (s.machines m) ▸ hu m)
  | syncComputeMerge m =>
    unfold step doSyncComputeMerge; dsimp only; split
    · exact hu
    · cases (s.machines m).sync.lastShared with
      | none => exact changesUnique_upd hu (hu m)
      | some sh =>
        dsimp only; split
        · exact changesUnique_upd hu (hu m)
        · split
          · exact changesUnique_upd hu (hu m)
          · split
            · split <;> exact changesUnique_upd hu (hu m)
            · cases merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
                  (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
              | ok _ =>
                dsimp only; split
                · exact changesUnique_upd hu (reconcileChangesOnMain_unique cfg _ (hu m))
                · exact changesUnique_upd hu (hu m)
              | conflict cfiles =>
                dsimp only; split
                · split
                  · exact revertWithBlockers_changesUnique hu m _ _ _
                  · exact changesUnique_upd hu (hu m)
                · unfold rollbackLostRace; dsimp only
                  split
                  · exact changesUnique_upd hu (hu m)
                  · split
                    · exact changesUnique_upd hu (hu m)
                    · rename_i target _ _
                      cases hrb : kernelRollback cfg s m target (some m) with
                      | ok s' =>
                        dsimp only
                        have hu' := kernelRollback_changesUnique hu m target (some m) hrb
                        exact changesUnique_upd hu' (hu' m)
                      | preLandBlocked => exact changesUnique_upd hu (hu m)
                      | noop => exact changesUnique_upd hu (hu m)
  | syncPush m la =>
    unfold step doSyncPush; dsimp only; split
    · exact hu
    · split
      · exact changesUnique_upd hu (inspectSelfSheet_changes cfg s m (s.machines m) ▸ hu m)
      · split <;> exact changesUnique_upd hu (inspectSelfSheet_changes cfg s m (s.machines m) ▸ hu m)
  | syncAdvanceLocal m =>
    unfold step doSyncAdvanceLocal; dsimp only; split
    · exact hu
    · cases (s.machines m).sync.lastShared with
      | none => exact hu
      | some _ =>
        dsimp only; split
        · exact hu
        · unfold kernelAdvanceShared; dsimp only; split
          · exact hu
          · exact changesUnique_upd hu (reconcileChangesOnMain_unique cfg _ (hu m))
  | syncReceiveVersions m =>
    unfold step doSyncReceiveVersions; dsimp only; split
    · exact hu
    · have h1 : ∀ (ps : List (MachineId × RemoteSheet)) (acc : MachineState),
          changesUnique acc.changes →
          changesUnique (ps.foldl (fun acc p =>
            if p.1 == m then acc
            else match p.2 with
              | .forgotten _ => acc
              | .active sheet =>
                let accA := sheet.changes.foldl (fun acc2 c =>
                  if c.2 < s.dag.length then receiveOneVersion cfg s.dag m acc2 c.2 false else acc2) acc
                receiveLandedFromSheet cfg s.dag m accA sheet true) acc).changes := by
        intro ps; induction ps with
        | nil => intro _ h; exact h
        | cons p rest ih =>
          intro acc h; simp only [List.foldl_cons]; apply ih
          split
          · exact h
          · cases p.2 with
            | forgotten _ => exact h
            | active sheet =>
              apply receiveLandedFromSheet_unique
              generalize sheet.changes = cs
              induction cs generalizing acc with
              | nil => exact h
              | cons c crest ih2 =>
                simp only [List.foldl_cons]; apply ih2
                split
                · exact receiveOneVersion_unique h
                · exact h
      have h2 : ∀ (vrs : List VersionRef) (acc : MachineState),
          changesUnique acc.changes →
          changesUnique (vrs.foldl (fun acc vr =>
            if vr.owner == m then acc
            else if !(landingCommitsFor s.dag acc.main vr.change vr.ver).isEmpty then
              receiveOneVersion cfg s.dag m acc vr.ver true
            else acc) acc).changes := by
        intro vrs; induction vrs with
        | nil => intro _ h; exact h
        | cons vr rest ih =>
          intro acc h; simp only [List.foldl_cons]; apply ih
          split
          · exact h
          · split
            · exact receiveOneVersion_unique h
            · exact h
      let ms1 := (s.machines m).acceptedSheets.foldl (fun acc p =>
        if p.1 == m then acc
        else match p.2 with
          | .forgotten _ => acc
          | .active sheet =>
            let accA := sheet.changes.foldl (fun acc2 c =>
              if c.2 < s.dag.length then receiveOneVersion cfg s.dag m acc2 c.2 false else acc2) acc
            receiveLandedFromSheet cfg s.dag m accA sheet true) (s.machines m)
      have hu1 : changesUnique ms1.changes := h1 _ _ (hu m)
      apply changesUnique_upd hu
      cases ms1.online
      · simp only [Bool.false_eq_true, ↓reduceIte]; exact hu1
      · simp only [↓reduceIte]; exact h2 _ _ hu1
  | syncCloseRemote m =>
    unfold step doSyncCloseRemote; dsimp only; split
    · exact hu
    · have hpre : ∀ (ps : List (MachineId × RemoteSheet)) (acc : MachineState),
          changesUnique acc.changes →
          changesUnique (ps.foldl (fun acc p =>
            if p.1 == m || (findRemoteSheet acc.seenSheets p.1).isNone then acc
            else match p.2 with
              | .forgotten _ => acc
              | .active sheet => receiveLandedFromSheet cfg s.dag m acc sheet false) acc).changes := by
        intro ps; induction ps with
        | nil => intro _ h; exact h
        | cons p rest ih =>
          intro acc h; simp only [List.foldl_cons]; apply ih
          split
          · exact h
          · cases p.2 with | forgotten _ => exact h | active _ => exact receiveLandedFromSheet_unique h
      apply changesUnique_upd hu
      apply map_changesUnique _ (closeOneChange_id cfg s m _)
      split
      · exact hpre _ _ (hu m)
      · exact hu m
  | syncReenqueueReverted m =>
    unfold step doSyncReenqueueReverted; dsimp only; split
    · exact hu
    · generalize pendingSyncReverts cfg.ignoreSyncOwner (!cfg.reenqueueBeforeShared)
        (!cfg.reenqueueBeforeShared && !cfg.reenqueueWithoutMainCatchup)
        s.dag (s.machines m).sync.lastShared (s.machines m).main m = revs
      have hfold : ∀ (rs : List (CommitId × CommitId × CommitId × CommitId)) (acc : State),
          (∀ x, changesUnique (acc.machines x).changes) →
          ∀ x, changesUnique ((rs.foldl (fun acc (_, targetL, ver, entryC) =>
            let mcur := acc.machines m
            let alreadyLive := match commitLanding acc.dag targetL with
              | some (ch, _) => liveVersion cfg.naiveDoubleLandRevert acc.dag mcur.main ch ver
              | none         => false
            let alreadyAsked :=
              if cfg.dedupOnlySameMain then false
              else mcur.reqLog.any (fun r => r.ver == ver && isAncestor acc.dag entryC r.mainAt)
            if alreadyLive || alreadyAsked then acc
            else kernelLandVersion cfg acc m ver) acc).machines x).changes := by
        intro rs; induction rs with
        | nil => intro _ h; exact h
        | cons r rest ih =>
          intro acc hacc; simp only [List.foldl_cons]; apply ih
          by_cases hcond : ((match commitLanding acc.dag r.2.1 with
            | some (ch, _) => liveVersion cfg.naiveDoubleLandRevert acc.dag (acc.machines m).main ch r.2.2.1
            | none => false) ||
            if cfg.dedupOnlySameMain then false
            else (acc.machines m).reqLog.any (fun r_1 => r_1.ver == r.2.2.1 && isAncestor acc.dag r.2.2.2 r_1.mainAt)) = true
          · simp only [hcond, ↓reduceIte]; exact hacc
          · simp only [hcond, Bool.false_eq_true, ↓reduceIte]; exact kernelLandVersion_changesUnique hacc m r.2.2.1
      exact hfold revs s hu
  | killSync m => exact changesUnique_upd hu (hu m)
  | setOnline m _ => exact changesUnique_upd hu (hu m)
  | setPreLandBlock m _ => exact changesUnique_upd hu (hu m)
  | resetRemote => exact hu
  | forcePushRemote _ => unfold step doForcePushRemote; dsimp only; split <;> exact hu
  | remoteDirectCommit _ _ _ _ => unfold step doRemoteDirectCommit; dsimp only; split <;> exact hu
  | forgetMachine _ => exact hu
  | reinstallMachine m =>
    unfold step doReinstallMachine; dsimp only; split
    · exact hu
    · exact changesUnique_upd hu (hu m)
  | deliverStaleSheet m _ _ =>
    unfold step doDeliverStaleSheet; dsimp only; split
    · exact hu
    · exact changesUnique_upd hu (hu m)
  | loseSelfSeq m => exact changesUnique_upd hu (hu m)
  | dupSitePush _ _ _ _ =>
    unfold step doDupSitePush; dsimp only
    have hite : ∀ (b : Bool) (shs : List (MachineId × RemoteSheet)) x,
        changesUnique ((if b then s else { s with remote := { s.remote with sheets := shs } }).machines x).changes :=
      fun b _ x => by cases b <;> exact hu x
    exact hite _ _

theorem reach_changesUnique {cfg : Cfg} {allowed : Act → Prop} {s : State}
    (hr : Reach cfg allowed s) (m : MachineId) :
    changesUnique (s.machines m).changes := by
  have hall : ∀ x, changesUnique (s.machines x).changes := by
    induction hr with
    | init => intro _; exact List.Pairwise.nil
    | step a _ _ ih => exact step_changesUnique ih a
  exact hall m

theorem mem_changes_findChange {cs : List ChangeEntry} (hu : changesUnique cs) {e : ChangeEntry}
    (he : e ∈ cs) : findChange cs e.id = some e := by
  unfold findChange
  induction cs with
  | nil => cases he
  | cons x rest ih =>
    rcases List.pairwise_cons.mp hu with ⟨hhead, htail⟩
    simp only [List.mem_cons] at he
    rcases he with rfl | hrest
    · simp only [List.find?_cons, beq_self_eq_true]
    · have hne : x.id ≠ e.id := hhead e hrest
      simp only [List.find?_cons, beq_false_of_ne hne]
      exact ih htail hrest

/-! ## Remote-sheet map helpers (`findRemoteSheet` / `upsertRemoteSheet`) -/

theorem findRemoteSheet_upsert_same (sheets : List (MachineId × RemoteSheet)) (m : MachineId)
    (rs : RemoteSheet) :
    findRemoteSheet (upsertRemoteSheet sheets m rs) m = some rs := by
  unfold findRemoteSheet
  induction sheets with
  | nil => simp [upsertRemoteSheet]
  | cons p rest ih =>
    rcases p with ⟨k, v⟩; unfold upsertRemoteSheet
    by_cases h : (k == m) = true
    · simp only [h, ↓reduceIte, List.find?_cons, beq_self_eq_true, Option.map_some]
    · simp only [h, Bool.false_eq_true, ↓reduceIte, List.find?_cons]; exact ih

theorem findRemoteSheet_upsert_other (sheets : List (MachineId × RemoteSheet)) {m k : MachineId}
    (rs : RemoteSheet) (hne : k ≠ m) :
    findRemoteSheet (upsertRemoteSheet sheets m rs) k = findRemoteSheet sheets k := by
  unfold findRemoteSheet
  induction sheets with
  | nil => simp [upsertRemoteSheet, beq_false_of_ne hne.symm]
  | cons p rest ih =>
    rcases p with ⟨k0, v0⟩; unfold upsertRemoteSheet
    by_cases h : (k0 == m) = true
    · have hk0m : k0 = m := beq_iff_eq.mp h
      subst hk0m
      simp only [beq_self_eq_true, ↓reduceIte, List.find?_cons, beq_false_of_ne hne.symm]
    · simp only [h, Bool.false_eq_true, ↓reduceIte, List.find?_cons]
      cases k0 == k
      · exact ih
      · rfl

theorem upsertRemoteSheet_unique {sheets : List (MachineId × RemoteSheet)}
    (hu : List.Pairwise (fun a b => a.1 ≠ b.1) sheets) (m : MachineId) (rs : RemoteSheet) :
    List.Pairwise (fun a b => a.1 ≠ b.1) (upsertRemoteSheet sheets m rs) := by
  induction sheets with
  | nil => exact List.pairwise_singleton _ _
  | cons p rest ih =>
    rcases p with ⟨k, v⟩; unfold upsertRemoteSheet
    rcases List.pairwise_cons.mp hu with ⟨hhead, htail⟩
    by_cases hkm : (k == m) = true
    · have hkmeq : k = m := beq_iff_eq.mp hkm
      simp only [hkm, ↓reduceIte]
      exact List.pairwise_cons.mpr ⟨fun y hy => hkmeq ▸ hhead y hy, htail⟩
    · simp only [hkm, Bool.false_eq_true, ↓reduceIte]
      have hkne : k ≠ m := fun h => hkm (beq_iff_eq.mpr h)
      refine List.pairwise_cons.mpr ⟨fun y hy => ?_, ih htail⟩
      have hmem : ∀ xs (y : MachineId × RemoteSheet), y ∈ upsertRemoteSheet xs m rs →
          y ∈ xs ∨ y = (m, rs) := by
        intro xs; induction xs with
        | nil => simp [upsertRemoteSheet]
        | cons q qr ih2 =>
          intro y hy; unfold upsertRemoteSheet at hy
          split at hy
          · simp only [List.mem_cons] at hy
            rcases hy with rfl | h1; exact Or.inr rfl; exact Or.inl (List.Mem.tail _ h1)
          · simp only [List.mem_cons] at hy
            rcases hy with rfl | h1; exact Or.inl (List.Mem.head _)
            rcases ih2 y h1 with h2 | h3; exact Or.inl (List.Mem.tail _ h2); exact Or.inr h3
      rcases hmem rest y hy with h1 | rfl
      · exact hhead y h1
      · exact hkne

theorem mem_findRemoteSheet_of_unique {sheets : List (MachineId × RemoteSheet)}
    (hu : List.Pairwise (fun a b => a.1 ≠ b.1) sheets) {m : MachineId} {rs : RemoteSheet}
    (hmem : (m, rs) ∈ sheets) : findRemoteSheet sheets m = some rs := by
  unfold findRemoteSheet
  induction sheets with
  | nil => cases hmem
  | cons p rest ih =>
    rcases List.pairwise_cons.mp hu with ⟨hhead, htail⟩
    simp only [List.mem_cons] at hmem
    rcases hmem with rfl | hrest
    · simp only [List.find?_cons, beq_self_eq_true, Option.map_some]
    · have hne : p.1 ≠ m := hhead (m, rs) hrest
      simp only [List.find?_cons, beq_false_of_ne hne]; exact ih htail hrest

end Multi
