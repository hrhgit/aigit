import AigitFormal.Multi.NoLoss

/-!
# Multi-machine protocol: Property 5 (`随时被杀不坏`)

Proves:
* `killSync_preserves_persistent`: killing the sync program wipes only `sync : SyncTmp` and
  leaves `dag`, `remote`, all other machines, and every persistent center field unchanged.
* `sync_revert_not_reenqueued_before_shared`: an unshared sync-revert is never prematurely
  re-enqueued (closing Question 3 Hole 1).
* `sync_revert_not_reenqueued_by_other`: another machine never re-enqueues `cr`'s sync-revert
  (closing Question 3 Hole 2).
* `sync_revert_reenqueued_at_most_once`: after `killSync` + `syncPull`, re-running
  `doSyncReenqueueReverted` is an exact no-op once every pending sync-revert is live or has a
  `ReqRecord` descending from its entry commit (closing Question 3 Hole 3).
* `killSync_trunk_steps_idempotent_when_synced`: killing a converged machine and re-running
  `syncPull` + `syncComputeMerge` + `syncAdvanceLocal` leaves `dag`, `remote`, and all
  persistent center state untouched and restores `sync.lastShared = some sh`.
-/

namespace Multi

/-- Killing machine `m`'s sync program wipes only volatile `sync` state and preserves `dag`,
`remote`, all other machines, and all persistent fields of `m`. -/
theorem killSync_preserves_persistent (s : State) (m : MachineId) :
    let s' := doKillSync s m
    s'.dag = s.dag ∧
    s'.remote = s.remote ∧
    (∀ m', m' ≠ m → s'.machines m' = s.machines m') ∧
    (s'.machines m).main = (s.machines m).main ∧
    (s'.machines m).changes = (s.machines m).changes ∧
    (s'.machines m).knownVersions = (s.machines m).knownVersions ∧
    (s'.machines m).cachedLandings = (s.machines m).cachedLandings ∧
    (s'.machines m).reqLog = (s.machines m).reqLog ∧
    (s'.machines m).sheetSeq = (s.machines m).sheetSeq ∧
    (s'.machines m).online = (s.machines m).online ∧
    (s'.machines m).forgotten = (s.machines m).forgotten ∧
    (s'.machines m).sync = SyncTmp.empty := by
  unfold doKillSync
  refine ⟨rfl, rfl, fun m' hne => updMachine_other hne, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  all_goals simp [updMachine_same]

/-- Under `cfg = {}` and `Act.isNormal`, a sync-marked revert `r` that has NOT yet entered
`remote.shared` is never returned by `pendingSyncReverts false true`. -/
theorem sync_revert_not_reenqueued_before_shared {s : State}
    (hr : Reach {} (fun a => a.isNormal = true) s)
    {m : MachineId} {remSh r t : CommitId} {cr : MachineId}
    (hrem : s.remote.shared = some remSh)
    (hsr : commitSyncRevertInfo s.dag r = some (t, cr))
    (hunsh : isAncestor s.dag r remSh = false)
    {item : CommitId × CommitId × CommitId × CommitId}
    (hmem : item ∈ pendingSyncReverts false true s.dag (s.machines m).sync.lastShared (s.machines m).main m) :
    item.1 ≠ r := by
  have ht := reach_trunkInv hr
  rw [mem_pendingSyncReverts_iff, List.mem_filterMap] at hmem
  rcases hmem with ⟨r0, _, hres⟩
  intro heq
  cases hsr0 : commitSyncRevertInfo s.dag r0 with
  | none => rw [hsr0] at hres; cases hres
  | some info =>
    rcases info with ⟨t0, cr0⟩
    rw [hsr0] at hres; dsimp only at hres
    split at hres; · cases hres
    cases hcl : commitLanding s.dag t0 with
    | none => rw [hcl] at hres; cases hres
    | some p =>
      rw [hcl] at hres; simp only [↓reduceIte] at hres
      cases hls : (s.machines m).sync.lastShared with
      | none => rw [hls] at hres; cases hres
      | some sh =>
        rw [hls] at hres; dsimp only at hres
        split at hres
        · rename_i hr0Sh
          cases hec : entryCommitOnFirstParent s.dag (s.machines m).main r0 with
          | none => rw [hec] at hres; cases hres
          | some ec =>
            rw [hec] at hres; injection hres with hit
            have hrEq : r0 = r := by rw [← hit] at heq; exact heq
            subst hrEq
            have hrRem := isAncestor_trans ht.dagWf hr0Sh (ht.lastSharedAnc m sh remSh hrem hls)
            rw [hrRem] at hunsh; cases hunsh
        · cases hres

/-- Another machine `m ≠ cr` never re-enqueues a sync-marked revert created by `cr`. -/
theorem sync_revert_not_reenqueued_by_other {d : Dag} {sh? : Option CommitId}
    {tip : CommitId} {m r t cr : CommitId}
    (hsr : commitSyncRevertInfo d r = some (t, cr))
    (hne : cr ≠ m)
    {item : CommitId × CommitId × CommitId × CommitId}
    (hmem : item ∈ pendingSyncReverts false true d sh? tip m) :
    item.1 ≠ r := by
  rw [mem_pendingSyncReverts_iff, List.mem_filterMap] at hmem
  rcases hmem with ⟨r0, _, hres⟩
  intro heq
  cases hsr0 : commitSyncRevertInfo d r0 with
  | none => rw [hsr0] at hres; cases hres
  | some info =>
    rcases info with ⟨t0, cr0⟩
    rw [hsr0] at hres; dsimp only at hres
    split at hres; · cases hres
    rename_i hown
    cases hcl : commitLanding d t0 with
    | none => rw [hcl] at hres; cases hres
    | some p =>
      rw [hcl] at hres; simp only [↓reduceIte] at hres
      cases sh? with
      | none => cases hres
      | some sh =>
        dsimp only at hres
        split at hres
        · cases hec : entryCommitOnFirstParent d tip r0 with
          | none => rw [hec] at hres; cases hres
          | some ec =>
            rw [hec] at hres; injection hres with hit
            have hrEq : r0 = r := by rw [← hit] at heq; exact heq
            subst hrEq
            rw [hsr] at hsr0; injection hsr0 with h1; injection h1 with _ hcrEq
            subst hcrEq
            simp at hown; exact hne hown
        · cases hres

/-- **Property 5 (`随时被杀不坏`, idempotent re-enqueue)**: Once every pending sync-revert in
`pendingSyncReverts false true s.dag (some sh) m.main m` is either live-landed or already has
a `ReqRecord` descending from its entry commit, killing `m`, pulling, and re-running
`doSyncReenqueueReverted` is an exact no-op (`s3 = s2`), creating zero extra requests or commits. -/
theorem sync_revert_reenqueued_at_most_once {s : State} {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh)
    (hon : (s.machines m).online = true)
    (hnotf : (s.machines m).forgotten = false)
    (hnotRemF : findRemoteSheet s.remote.sheets m ≠ some .forgotten)
    (hdHandled : ∀ it ∈ pendingSyncReverts false true s.dag (some sh) (s.machines m).main m,
      (match commitLanding s.dag it.2.1 with
        | some (ch, _) => liveVersion false s.dag (s.machines m).main ch it.2.2.1
        | none         => false) = true ∨
      (s.machines m).reqLog.any (fun r => r.ver == it.2.2.1 && isAncestor s.dag it.2.2.2 r.mainAt) = true) :
    let s1 := doKillSync s m
    let s2 := doSyncPull {} s1 m
    doSyncReenqueueReverted {} s2 m = s2 := by
  let s2 := doSyncPull {} (doKillSync s m) m
  have hnotFBeq : (findRemoteSheet s.remote.sheets m == some .forgotten) = false :=
    beq_false_of_ne hnotRemF
  have hs2Dag : s2.dag = s.dag := by
    dsimp only [s2]; unfold doSyncPull doKillSync
    simp [hon, hnotf, hnotFBeq, updMachine_same]
  have hs2Main : (s2.machines m).main = (s.machines m).main := by
    dsimp only [s2]; unfold doSyncPull doKillSync
    simp [hon, hnotf, hnotFBeq, updMachine_same]
  have hs2Ls : (s2.machines m).sync.lastShared = some sh := by
    dsimp only [s2]; unfold doSyncPull doKillSync
    simp [hon, hnotf, hnotFBeq, hrem, updMachine_same]
  have hs2Req : (s2.machines m).reqLog = (s.machines m).reqLog := by
    dsimp only [s2]; unfold doSyncPull doKillSync
    simp [hon, hnotf, hnotFBeq, updMachine_same]
  have hs2Fg : (s2.machines m).forgotten = false := by
    dsimp only [s2]; unfold doSyncPull doKillSync
    simp [hon, hnotf, hnotFBeq, updMachine_same]
  change doSyncReenqueueReverted {} s2 m = s2
  unfold doSyncReenqueueReverted
  simp only [hs2Fg, Bool.or_false, Bool.false_eq_true, ↓reduceIte, Bool.not_false,
             hs2Dag, hs2Ls, hs2Main]
  have hfold : ∀ rs : List (CommitId × CommitId × CommitId × CommitId),
      (∀ it ∈ rs,
        (match commitLanding s.dag it.2.1 with
          | some (ch, _) => liveVersion false s.dag (s.machines m).main ch it.2.2.1
          | none         => false) = true ∨
        (s.machines m).reqLog.any (fun r => r.ver == it.2.2.1 && isAncestor s.dag it.2.2.2 r.mainAt) = true) →
      rs.foldl (fun acc (_, targetL, ver, entryC) =>
        let mcur := acc.machines m
        let alreadyLive := match commitLanding acc.dag targetL with
          | some (ch, _) => liveVersion false acc.dag mcur.main ch ver
          | none         => false
        let alreadyAsked := mcur.reqLog.any (fun r => r.ver == ver && isAncestor acc.dag entryC r.mainAt)
        if alreadyLive || alreadyAsked then acc
        else kernelLandVersion {} acc m ver) s2 = s2 := by
    intro rs
    induction rs with
    | nil => intro _; rfl
    | cons it rest ih =>
      intro hall
      simp only [List.foldl_cons]
      have hit := hall it (List.Mem.head _)
      have hcond : ((match commitLanding s2.dag it.2.1 with
          | some (ch, _) => liveVersion false s2.dag (s2.machines m).main ch it.2.2.1
          | none         => false) ||
          (s2.machines m).reqLog.any (fun r => r.ver == it.2.2.1 && isAncestor s2.dag it.2.2.2 r.mainAt)) = true := by
        rw [hs2Dag, hs2Main, hs2Req, Bool.or_eq_true]; exact hit
      simp only [hcond, ↓reduceIte]
      exact ih (fun x hx => hall x (List.Mem.tail _ hx))
  exact hfold _ hdHandled

/-- **Property 5 (`随时被杀不坏`, trunk restart idempotence)**: Killing a converged machine `m`
and re-running `syncPull`, `syncComputeMerge`, and `syncAdvanceLocal` leaves `dag`, `remote`,
every other machine, and all persistent fields of `m` unchanged, and restores
`sync.lastShared = some sh`, `sync.pendingMerge = none`, `sync.mainConflict = false`. -/
theorem killSync_trunk_steps_idempotent_when_synced {s : State} {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh)
    (hmain : (s.machines m).main = sh)
    (hon : (s.machines m).online = true)
    (hnotf : (s.machines m).forgotten = false)
    (hnotRemF : findRemoteSheet s.remote.sheets m ≠ some .forgotten) :
    let s' := run {} s [.killSync m, .syncPull m, .syncComputeMerge m, .syncAdvanceLocal m]
    s'.dag = s.dag ∧
    s'.remote = s.remote ∧
    (∀ m', m' ≠ m → s'.machines m' = s.machines m') ∧
    (s'.machines m).main = sh ∧
    (s'.machines m).changes = (s.machines m).changes ∧
    (s'.machines m).knownVersions = (s.machines m).knownVersions ∧
    (s'.machines m).cachedLandings = (s.machines m).cachedLandings ∧
    (s'.machines m).reqLog = (s.machines m).reqLog ∧
    (s'.machines m).sync.lastShared = some sh ∧
    (s'.machines m).sync.pendingMerge = none ∧
    (s'.machines m).sync.mainConflict = false := by
  have hnotFBeq : (findRemoteSheet s.remote.sheets m == some .forgotten) = false :=
    beq_false_of_ne hnotRemF
  simp only [run, List.foldl_cons, List.foldl_nil, step,
             doKillSync, doSyncPull, doSyncComputeMerge, doSyncAdvanceLocal, kernelAdvanceShared,
             hon, hnotf, hnotFBeq, hrem, hmain, updMachine_same, beq_self_eq_true,
             Bool.not_true, Bool.false_or, Bool.true_or, Bool.false_and, Bool.false_eq_true,
             ↓reduceIte, and_self, and_true, true_and]
  intro m' hne
  simp [updMachine_other hne]

end Multi
