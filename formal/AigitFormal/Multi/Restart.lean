import AigitFormal.Multi.NoLoss

/-!
# Multi-machine protocol: Property 5 (`随时被杀不坏`, F-02, F-21, F-27)

Proves:
* `killSync_preserves_persistent`: killing the sync program wipes ONLY `sync : SyncTmp` and
  preserves `dag`, `remote`, all other machines, and every persistent center & sheet field
  (including `seenSheets`, `acceptedSheets`, `selfSheetCopy`, `selfSheetSeen`, `site`,
  `dupMachine`, `preLandBlocksRollback`, F-21).
* `sync_revert_not_reenqueued_before_shared`: an unshared sync-rollback/revert is never
  prematurely re-enqueued.
* `sync_revert_not_reenqueued_before_main_caught_up` (Rule 2 / F-02): before `m.main` includes
  `m.sync.lastShared`, `doSyncReenqueueReverted {} s m = s` (exact no-op).
* `sync_revert_not_reenqueued_by_other`: another machine never re-enqueues `cr`'s sync-revert.
* `sync_revert_reenqueued_at_most_once`: kill + pull + re-enqueue is an exact no-op once handled.
* `killSync_trunk_steps_idempotent_when_synced`: kill + pull + computeMerge + advanceLocal is
  idempotent on a converged machine.
* `killSync_closeRemote_no_extra_close` (F-27): killing and re-running `doSyncCloseRemote` NEVER
  closes any change that `doSyncCloseRemote` would not already have closed before the kill!
-/

namespace Multi

/-- Killing machine `m`'s sync program wipes only volatile `sync` state and preserves `dag`,
`remote`, all other machines, and all persistent fields of `m` (including `seenSheets` and
`acceptedSheets`, F-21). -/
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
    (s'.machines m).site = (s.machines m).site ∧
    (s'.machines m).sheetSeq = (s.machines m).sheetSeq ∧
    (s'.machines m).selfSheetCopy = (s.machines m).selfSheetCopy ∧
    (s'.machines m).selfSheetSeen = (s.machines m).selfSheetSeen ∧
    (s'.machines m).seenSheets = (s.machines m).seenSheets ∧
    (s'.machines m).acceptedSheets = (s.machines m).acceptedSheets ∧
    (s'.machines m).online = (s.machines m).online ∧
    (s'.machines m).forgotten = (s.machines m).forgotten ∧
    (s'.machines m).dupMachine = (s.machines m).dupMachine ∧
    (s'.machines m).preLandBlocksRollback = (s.machines m).preLandBlocksRollback ∧
    (s'.machines m).sync = SyncTmp.empty := by
  unfold doKillSync
  refine ⟨rfl, rfl, fun m' hne => updMachine_other hne, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  all_goals simp [updMachine_same]

/-- Under `cfg = {}` and `Act.isNormal`, a sync-marked revert/rollback `r` that has NOT yet entered
`remote.shared` is never returned by `pendingSyncReverts false true true`. -/
theorem sync_revert_not_reenqueued_before_shared {s : State}
    (hr : Reach {} (fun a => a.isNormal = true) s)
    {m : MachineId} {remSh r : CommitId} {ts : List CommitId} {cr : MachineId}
    (hrem : s.remote.shared = some remSh)
    (hsr : commitSyncRevertTargets s.dag r = some (ts, cr))
    (hunsh : isAncestor s.dag r remSh = false)
    {item : CommitId × CommitId × CommitId × CommitId}
    (hmem : item ∈ pendingSyncReverts false true true s.dag (s.machines m).sync.lastShared (s.machines m).main m) :
    item.1 ≠ r := by
  have ht := reach_trunkInv hr
  rw [mem_pendingSyncReverts_iff] at hmem
  split at hmem; · cases hmem
  rw [List.mem_flatMap] at hmem
  rcases hmem with ⟨r0, _, hres⟩
  intro heq
  cases hsr0 : commitSyncRevertTargets s.dag r0 with
  | none => rw [hsr0] at hres; cases hres
  | some info =>
    rcases info with ⟨ts0, cr0⟩
    rw [hsr0] at hres; dsimp only at hres
    split at hres; · cases hres
    rw [List.mem_filterMap] at hres
    rcases hres with ⟨t0, _, htRes⟩
    cases hcl : commitLanding s.dag t0 with
    | none => rw [hcl] at htRes; cases htRes
    | some p =>
      rw [hcl] at htRes; simp only [↓reduceIte] at htRes
      cases hls : (s.machines m).sync.lastShared with
      | none => rw [hls] at htRes; cases htRes
      | some sh =>
        rw [hls] at htRes; dsimp only at htRes
        split at htRes
        · rename_i hr0Sh
          cases hec : entryCommitOnFirstParent s.dag (s.machines m).main r0 with
          | none => rw [hec] at htRes; cases htRes
          | some ec =>
            rw [hec] at htRes; injection htRes with hit
            have hrEq : r0 = r := by rw [← hit] at heq; exact heq
            subst hrEq
            have hrRem := isAncestor_trans ht.dagWf hr0Sh (ht.lastSharedAnc m sh remSh hrem hls)
            rw [hrRem] at hunsh; cases hunsh
        · cases htRes

/-- **Rule 2 / F-02 safety**: Before `m.main` has caught up to `m.sync.lastShared` (`isAncestor d
sh m.main = false`, or `lastShared = none`), `doSyncReenqueueReverted {} s m` is an exact no-op
(`= s`), ruling out the premature re-enqueue window of review F-02. -/
theorem sync_revert_not_reenqueued_before_main_caught_up (s : State) (m : MachineId)
    (hnot : match (s.machines m).sync.lastShared with
      | some sh => isAncestor s.dag sh (s.machines m).main = false
      | none    => true) :
    doSyncReenqueueReverted {} s m = s := by
  unfold doSyncReenqueueReverted
  dsimp only; split; · rfl
  have hempty : pendingSyncReverts false true true s.dag (s.machines m).sync.lastShared (s.machines m).main m = [] := by
    unfold pendingSyncReverts
    cases hls : (s.machines m).sync.lastShared with
    | none => rfl
    | some sh => rw [hls] at hnot; simp [hnot]
  simp only [Bool.not_false, Bool.and_self, hempty, List.foldl_nil]

/-- Another machine `m ≠ cr` never re-enqueues a sync-marked revert/rollback created by `cr`. -/
theorem sync_revert_not_reenqueued_by_other {d : Dag} {sh? : Option CommitId}
    {tip : CommitId} {m r cr : CommitId} {ts : List CommitId}
    (hsr : commitSyncRevertTargets d r = some (ts, cr))
    (hne : cr ≠ m)
    {item : CommitId × CommitId × CommitId × CommitId}
    (hmem : item ∈ pendingSyncReverts false true true d sh? tip m) :
    item.1 ≠ r := by
  rw [mem_pendingSyncReverts_iff] at hmem
  split at hmem; · cases hmem
  rw [List.mem_flatMap] at hmem
  rcases hmem with ⟨r0, _, hres⟩
  intro heq
  cases hsr0 : commitSyncRevertTargets d r0 with
  | none => rw [hsr0] at hres; cases hres
  | some info =>
    rcases info with ⟨ts0, cr0⟩
    rw [hsr0] at hres; dsimp only at hres
    split at hres; · cases hres
    rename_i hown
    rw [List.mem_filterMap] at hres
    rcases hres with ⟨t0, _, htRes⟩
    cases hcl : commitLanding d t0 with
    | none => rw [hcl] at htRes; cases htRes
    | some p =>
      rw [hcl] at htRes; simp only [↓reduceIte] at htRes
      cases sh? with
      | none => cases htRes
      | some sh =>
        dsimp only at htRes
        split at htRes
        · cases hec : entryCommitOnFirstParent d tip r0 with
          | none => rw [hec] at htRes; cases htRes
          | some ec =>
            rw [hec] at htRes; injection htRes with hit
            have hrEq : r0 = r := by rw [← hit] at heq; exact heq
            subst hrEq
            rw [hsr] at hsr0; injection hsr0 with h1; injection h1 with _ hcrEq
            subst hcrEq; simp at hown; exact hne hown
        · cases htRes

/-- Helper: when `m`'s own sheet on remote is absent or active with matching `site`,
`inspectSelfSheet` succeeds and preserves `main`, `changes`, `knownVersions`, `reqLog`, `forgotten`,
`dupMachine`, and `sync`. -/
private theorem inspectSelfSheet_ok_of_self {s : State} {m : MachineId}
    (hself : ∀ rs, findRemoteSheet s.remote.sheets m = some rs →
      ∃ sh, rs = .active sh ∧ sh.site = (s.machines m).site) :
    (inspectSelfSheet {} s m (s.machines m)).2 = true ∧
    (inspectSelfSheet {} s m (s.machines m)).1.main = (s.machines m).main ∧
    (inspectSelfSheet {} s m (s.machines m)).1.changes = (s.machines m).changes ∧
    (inspectSelfSheet {} s m (s.machines m)).1.knownVersions = (s.machines m).knownVersions ∧
    (inspectSelfSheet {} s m (s.machines m)).1.cachedLandings = (s.machines m).cachedLandings ∧
    (inspectSelfSheet {} s m (s.machines m)).1.reqLog = (s.machines m).reqLog ∧
    (inspectSelfSheet {} s m (s.machines m)).1.forgotten = (s.machines m).forgotten ∧
    (inspectSelfSheet {} s m (s.machines m)).1.dupMachine = (s.machines m).dupMachine := by
  unfold inspectSelfSheet; dsimp only
  cases h : findRemoteSheet s.remote.sheets m with
  | none => exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
  | some rs =>
    rcases hself rs h with ⟨sh, rfl, hsite⟩
    simp only [hsite, bne_self_eq_false, Bool.and_false, Bool.false_eq_true, ↓reduceIte]
    exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

/-- **Property 5 (`随时被杀不坏`, idempotent re-enqueue)**: Once every pending sync-revert is
either live-landed or already has a `ReqRecord` descending from its entry commit, killing `m`,
pulling, and re-running `doSyncReenqueueReverted` is an exact no-op (`s3 = s2`). -/
theorem sync_revert_reenqueued_at_most_once {s : State} {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh)
    (hon : (s.machines m).online = true)
    (hnotf : (s.machines m).forgotten = false)
    (hnotd : (s.machines m).dupMachine = false)
    (hself : ∀ rs, findRemoteSheet s.remote.sheets m = some rs →
      ∃ sh0, rs = .active sh0 ∧ sh0.site = (s.machines m).site)
    (hdHandled : ∀ it ∈ pendingSyncReverts false true true s.dag (some sh) (s.machines m).main m,
      (match commitLanding s.dag it.2.1 with
        | some (ch, _) => liveVersion false s.dag (s.machines m).main ch it.2.2.1
        | none         => false) = true ∨
      (s.machines m).reqLog.any (fun r => r.ver == it.2.2.1 && isAncestor s.dag it.2.2.2 r.mainAt) = true) :
    let s1 := doKillSync s m
    let s2 := doSyncPull {} s1 m
    doSyncReenqueueReverted {} s2 m = s2 := by
  let s1 := doKillSync s m
  let s2 := doSyncPull {} s1 m
  have hin : (inspectSelfSheet {} s1 m (s1.machines m)).2 = true ∧
      (inspectSelfSheet {} s1 m (s1.machines m)).1.main = (s.machines m).main ∧
      (inspectSelfSheet {} s1 m (s1.machines m)).1.reqLog = (s.machines m).reqLog ∧
      (inspectSelfSheet {} s1 m (s1.machines m)).1.forgotten = false ∧
      (inspectSelfSheet {} s1 m (s1.machines m)).1.dupMachine = false := by
    have h0 := inspectSelfSheet_ok_of_self (s := s1) (m := m) (fun rs hr => by
      dsimp only [s1, doKillSync] at hr ⊢; rw [updMachine_same]; exact hself rs hr)
    dsimp only [s1, doKillSync] at h0 ⊢; simp only [updMachine_same, hnotf, hnotd] at h0
    exact ⟨h0.1, h0.2.1, h0.2.2.2.2.2.1, h0.2.2.2.2.2.2.1, h0.2.2.2.2.2.2.2⟩
  have hs1g : (!(s1.machines m).online || (s1.machines m).forgotten || (s1.machines m).dupMachine) = false := by
    dsimp only [s1, doKillSync]; simp [updMachine_same, hon, hnotf, hnotd]
  have hs2Dag : s2.dag = s.dag := by
    dsimp only [s2]; unfold doSyncPull; simp [hs1g, hin.1, s1, doKillSync]
  have hs2Main : (s2.machines m).main = (s.machines m).main := by
    dsimp only [s2]; unfold doSyncPull; simp [hs1g, hin.1, updMachine_same, hin.2.1]
  have hs2Ls : (s2.machines m).sync.lastShared = some sh := by
    dsimp only [s2]; unfold doSyncPull; simp [hs1g, hin.1, updMachine_same, s1, doKillSync, hrem]
  have hs2Req : (s2.machines m).reqLog = (s.machines m).reqLog := by
    dsimp only [s2]; unfold doSyncPull; simp [hs1g, hin.1, updMachine_same, hin.2.2.1]
  have hs2Fg : (s2.machines m).forgotten = false := by
    dsimp only [s2]; unfold doSyncPull; simp [hs1g, hin.1, updMachine_same, hin.2.2.2.1]
  have hs2Dup : (s2.machines m).dupMachine = false := by
    dsimp only [s2]; unfold doSyncPull; simp [hs1g, hin.1, updMachine_same, hin.2.2.2.2]
  change doSyncReenqueueReverted {} s2 m = s2
  unfold doSyncReenqueueReverted
  simp only [hs2Fg, hs2Dup, Bool.or_false, Bool.false_eq_true, ↓reduceIte, Bool.not_false, Bool.and_self,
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
    intro rs; induction rs with
    | nil => intro _; rfl
    | cons it rest ih =>
      intro hall; simp only [List.foldl_cons]
      have hcond : ((match commitLanding s2.dag it.2.1 with
          | some (ch, _) => liveVersion false s2.dag (s2.machines m).main ch it.2.2.1
          | none         => false) ||
          (s2.machines m).reqLog.any (fun r => r.ver == it.2.2.1 && isAncestor s2.dag it.2.2.2 r.mainAt)) = true := by
        rw [hs2Dag, hs2Main, hs2Req, Bool.or_eq_true]; exact hall it (List.Mem.head _)
      simp only [hcond, ↓reduceIte]; exact ih (fun x hx => hall x (List.Mem.tail _ hx))
  exact hfold _ hdHandled

/-- **Property 5 (`随时被杀不坏`, trunk restart idempotence)**: Killing a converged machine `m`
and re-running `syncPull`, `syncComputeMerge`, and `syncAdvanceLocal` leaves `dag`, `remote`,
every other machine, and all persistent center state unchanged, and restores `lastShared = some sh`,
`pendingMerge = none`, `mainConflict = false`, `preLandBlocked = false`. -/
theorem killSync_trunk_steps_idempotent_when_synced {s : State} {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh)
    (hmain : (s.machines m).main = sh)
    (hon : (s.machines m).online = true)
    (hnotf : (s.machines m).forgotten = false)
    (hnotd : (s.machines m).dupMachine = false)
    (hself : ∀ rs, findRemoteSheet s.remote.sheets m = some rs →
      ∃ sh0, rs = .active sh0 ∧ sh0.site = (s.machines m).site) :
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
    (s'.machines m).sync.mainConflict = false ∧
    (s'.machines m).sync.preLandBlocked = false := by
  let s1 := doKillSync s m
  have h0 := inspectSelfSheet_ok_of_self (s := s1) (m := m) (fun rs hr => by
    dsimp only [s1, doKillSync] at hr ⊢; rw [updMachine_same]; exact hself rs hr)
  dsimp only [s1, doKillSync] at h0
  simp only [updMachine_same, hmain, hnotf, hnotd] at h0
  simp only [run, List.foldl_cons, List.foldl_nil, step,
             doKillSync, doSyncPull, doSyncComputeMerge, doSyncAdvanceLocal, kernelAdvanceShared,
             hon, hnotf, hnotd, hrem, hmain, updMachine_same, beq_self_eq_true,
             Bool.not_true, Bool.false_or, Bool.true_or, Bool.false_and, Bool.false_eq_true,
             ↓reduceIte, h0.1, h0.2.1, h0.2.2.1, h0.2.2.2.1, h0.2.2.2.2.1, h0.2.2.2.2.2.1,
             h0.2.2.2.2.2.2.1, h0.2.2.2.2.2.2.2, and_self, and_true, true_and]
  intro m' hne; simp [updMachine_other hne]

/-- **Property 5 (`随时被杀不坏` — "不多关", F-27)**: Killing `m` and running `doSyncCloseRemote`
NEVER closes any change that `doSyncCloseRemote` would not already have closed before the kill
(holds universally on ANY state `s`, converged or not, fixing the old `lastShared = none => true`
bug!). -/
theorem killSync_closeRemote_no_extra_close (s : State) (m : MachineId) :
    let csBefore := ((doSyncCloseRemote {} s m).machines m).changes
    let csAfter  := ((doSyncCloseRemote {} (doKillSync s m) m).machines m).changes
    csAfter.length = csBefore.length ∧
    ∀ i (h1 : i < csAfter.length) (h2 : i < csBefore.length),
      (csAfter[i]'h1).closed.isSome = true → (csBefore[i]'h2).closed.isSome = true := by
  have hpreEq : ∀ (ps : List (MachineId × RemoteSheet)) (a b : MachineState),
      a.main = b.main → a.changes = b.changes → a.knownVersions = b.knownVersions →
      a.seenSheets = b.seenSheets → a.acceptedSheets = b.acceptedSheets →
      let a' := ps.foldl (fun acc (other, rs) =>
        if other == m || (findRemoteSheet acc.seenSheets other).isNone then acc
        else match rs with | .forgotten _ => acc | .active sheet => receiveLandedFromSheet {} s.dag m acc sheet false) a
      let b' := ps.foldl (fun acc (other, rs) =>
        if other == m || (findRemoteSheet acc.seenSheets other).isNone then acc
        else match rs with | .forgotten _ => acc | .active sheet => receiveLandedFromSheet {} s.dag m acc sheet false) b
      a'.main = b'.main ∧ a'.changes = b'.changes ∧ a'.knownVersions = b'.knownVersions ∧
      a'.seenSheets = b'.seenSheets ∧ a'.acceptedSheets = b'.acceptedSheets ∧
      a'.sync = a.sync ∧ b'.sync = b.sync := by
    have hrec1 : ∀ (ver : CommitId) (a b : MachineState),
        a.main = b.main → a.changes = b.changes → a.knownVersions = b.knownVersions →
        a.seenSheets = b.seenSheets → a.acceptedSheets = b.acceptedSheets →
        let a' := receiveOneVersion {} s.dag m a ver true
        let b' := receiveOneVersion {} s.dag m b ver true
        a'.main = b'.main ∧ a'.changes = b'.changes ∧ a'.knownVersions = b'.knownVersions ∧
        a'.seenSheets = b'.seenSheets ∧ a'.acceptedSheets = b'.acceptedSheets ∧
        a'.sync = a.sync ∧ b'.sync = b.sync := by
      intro ver a b hma hch hkv hse hac
      unfold receiveOneVersion; dsimp only; rw [hma, hch, hkv]
      cases commitVersionInfo s.dag ver with
      | none => exact ⟨rfl, rfl, rfl, hse, hac, rfl, rfl⟩
      | some info =>
        dsimp only; split; · exact ⟨rfl, rfl, rfl, hse, hac, rfl, rfl⟩
        cases findChange b.changes info.1 with
        | none =>
          dsimp only [reconcileChangesOnMain]
          rw [hma, hch, hkv]; exact ⟨rfl, rfl, rfl, hse, hac, rfl, rfl⟩
        | some e =>
          dsimp only; split; · exact ⟨rfl, rfl, rfl, hse, hac, rfl, rfl⟩
          split; · exact ⟨rfl, rfl, rfl, hse, hac, rfl, rfl⟩
          dsimp only [reconcileChangesOnMain]
          rw [hma, hch, hkv]; exact ⟨rfl, rfl, rfl, hse, hac, rfl, rfl⟩
    have hland1 : ∀ (sheet : StatusSheet) (a b : MachineState),
        a.main = b.main → a.changes = b.changes → a.knownVersions = b.knownVersions →
        a.seenSheets = b.seenSheets → a.acceptedSheets = b.acceptedSheets →
        let a' := receiveLandedFromSheet {} s.dag m a sheet false
        let b' := receiveLandedFromSheet {} s.dag m b sheet false
        a'.main = b'.main ∧ a'.changes = b'.changes ∧ a'.knownVersions = b'.knownVersions ∧
        a'.seenSheets = b'.seenSheets ∧ a'.acceptedSheets = b'.acceptedSheets ∧
        a'.sync = a.sync ∧ b'.sync = b.sync := by
      intro sheet; unfold receiveLandedFromSheet; generalize sheet.landed = les
      induction les with
      | nil => intro a b h1 h2 h3 h4 h5; exact ⟨h1, h2, h3, h4, h5, rfl, rfl⟩
      | cons le rest ih =>
        intro a b h1 h2 h3 h4 h5; simp only [List.foldl_cons]
        have hstep : let a0 := if (decide (le.ver < s.dag.length) && !a.knownVersions.contains le.ver) then
            if (match findChange a.changes le.change with | some e => e.closed.isNone | none => false) then
              receiveOneVersion {} s.dag m a le.ver true else a else a
          let b0 := if (decide (le.ver < s.dag.length) && !b.knownVersions.contains le.ver) then
            if (match findChange b.changes le.change with | some e => e.closed.isNone | none => false) then
              receiveOneVersion {} s.dag m b le.ver true else b else b
          a0.main = b0.main ∧ a0.changes = b0.changes ∧ a0.knownVersions = b0.knownVersions ∧
          a0.seenSheets = b0.seenSheets ∧ a0.acceptedSheets = b0.acceptedSheets ∧
          a0.sync = a.sync ∧ b0.sync = b.sync := by
          dsimp only; rw [h2, h3]; split
          · cases findChange b.changes le.change with
            | none => exact ⟨h1, h2, h3, h4, h5, rfl, rfl⟩
            | some e =>
              dsimp only; split
              · exact hrec1 le.ver a b h1 h2 h3 h4 h5
              · exact ⟨h1, h2, h3, h4, h5, rfl, rfl⟩
          · exact ⟨h1, h2, h3, h4, h5, rfl, rfl⟩
        have hr := ih _ _ hstep.1 hstep.2.1 hstep.2.2.1 hstep.2.2.2.1 hstep.2.2.2.2.1
        exact ⟨hr.1, hr.2.1, hr.2.2.1, hr.2.2.2.1, hr.2.2.2.2.1,
               hr.2.2.2.2.2.1.trans hstep.2.2.2.2.2.1, hr.2.2.2.2.2.2.trans hstep.2.2.2.2.2.2⟩
    intro ps; induction ps with
    | nil => intro a b h1 h2 h3 h4 h5; exact ⟨h1, h2, h3, h4, h5, rfl, rfl⟩
    | cons p rest ih =>
      intro a b h1 h2 h3 h4 h5; simp only [List.foldl_cons]
      have hstep : let a0 := if p.1 == m || (findRemoteSheet a.seenSheets p.1).isNone then a
          else match p.2 with | .forgotten _ => a | .active sheet => receiveLandedFromSheet {} s.dag m a sheet false
        let b0 := if p.1 == m || (findRemoteSheet b.seenSheets p.1).isNone then b
          else match p.2 with | .forgotten _ => b | .active sheet => receiveLandedFromSheet {} s.dag m b sheet false
        a0.main = b0.main ∧ a0.changes = b0.changes ∧ a0.knownVersions = b0.knownVersions ∧
        a0.seenSheets = b0.seenSheets ∧ a0.acceptedSheets = b0.acceptedSheets ∧
        a0.sync = a.sync ∧ b0.sync = b.sync := by
        dsimp only; rw [h4]; split
        · exact ⟨h1, h2, h3, h4, h5, rfl, rfl⟩
        · cases p.2 with
          | forgotten _ => exact ⟨h1, h2, h3, h4, h5, rfl, rfl⟩
          | active sheet => exact hland1 sheet a b h1 h2 h3 h4 h5
      have hr := ih _ _ hstep.1 hstep.2.1 hstep.2.2.1 hstep.2.2.2.1 hstep.2.2.2.2.1
      exact ⟨hr.1, hr.2.1, hr.2.2.1, hr.2.2.2.1, hr.2.2.2.2.1,
             hr.2.2.2.2.2.1.trans hstep.2.2.2.2.2.1, hr.2.2.2.2.2.2.trans hstep.2.2.2.2.2.2⟩
  have hcloseMono : ∀ (a b : MachineState) (e : ChangeEntry),
      a.main = b.main → a.knownVersions = b.knownVersions →
      a.seenSheets = b.seenSheets → a.acceptedSheets = b.acceptedSheets →
      a.sync.lastShared = none →
      (closeOneChange {} (doKillSync s m) m a e).closed.isSome = true →
      (closeOneChange {} s m b e).closed.isSome = true := by
    intro a b e hma hkv hse hac hlsNone hcl
    unfold closeOneChange at hcl ⊢
    simp only [Bool.false_eq_true, ↓reduceIte, doKillSync] at hcl ⊢
    split at hcl
    · split; exact hcl; rename_i h1 h2; exact absurd h1 h2
    · rename_i hng; simp only [hng, ↓reduceIte]
      rw [hma, hkv, hse, hac, hlsNone] at hcl
      cases findRemoteSheet b.seenSheets e.owner with
      | none => exact hcl
      | some _ =>
        cases findRemoteSheet b.acceptedSheets e.owner with
        | none => exact hcl
        | some rs =>
          cases rs with
          | forgotten _ => rfl
          | active sheet =>
            dsimp only at hcl ⊢
            split at hcl
            · split; exact hcl; rename_i h1 h2; exact absurd h1 h2
            · rename_i hnc; simp only [hnc, ↓reduceIte]
              split at hcl
              · simp only [Bool.not_false, Bool.or_true, Bool.true_or, ↓reduceIte] at hcl
                have : e.closed.isSome = false := by
                  cases h0 : e.closed.isSome; rfl; simp [h0] at hng
                rw [this] at hcl; cases hcl
              · rename_i hne; simp only [hne, ↓reduceIte]
                split at hcl
                · simp only [Bool.not_true, ↓reduceIte]; rename_i ha; rw [ha] at hcl; exact hcl
                · rename_i hall; simp only [hall, ↓reduceIte]
                  split at hcl
                  · rename_i hlive; simp only [hlive, ↓reduceIte]; exact hcl
                  · rename_i hnlive; simp only [hnlive, ↓reduceIte]
                    split at hcl
                    · rename_i hclv; simp only [hclv, ↓reduceIte]; exact hcl
                    · simp only [Bool.not_false, Bool.or_true, Bool.true_or, ↓reduceIte] at hcl
                      have : e.closed.isSome = false := by
                        cases h0 : e.closed.isSome; rfl; simp [h0] at hng
                      rw [this] at hcl; cases hcl
  dsimp only; unfold doSyncCloseRemote
  by_cases hfg : ((s.machines m).forgotten || (s.machines m).dupMachine) = true
  · have hfgK : (((doKillSync s m).machines m).forgotten || ((doKillSync s m).machines m).dupMachine) = true := by
      unfold doKillSync; simp [updMachine_same, hfg]
    simp only [hfg, hfgK, ↓reduceIte, doKillSync, updMachine_same]
    exact ⟨rfl, fun _ _ _ h => h⟩
  · have hfgK : (((doKillSync s m).machines m).forgotten || ((doKillSync s m).machines m).dupMachine) = false := by
      unfold doKillSync; simp [updMachine_same, hfg]
    simp only [hfg, hfgK, Bool.false_eq_true, ↓reduceIte, updMachine_same]
    have hkillSync : ((doKillSync s m).machines m).sync.lastShared = none := by
      unfold doKillSync; simp [updMachine_same, SyncTmp.empty]
    have hkillMeta : ((doKillSync s m).machines m).main = (s.machines m).main ∧
        ((doKillSync s m).machines m).changes = (s.machines m).changes ∧
        ((doKillSync s m).machines m).knownVersions = (s.machines m).knownVersions ∧
        ((doKillSync s m).machines m).seenSheets = (s.machines m).seenSheets ∧
        ((doKillSync s m).machines m).acceptedSheets = (s.machines m).acceptedSheets ∧
        ((doKillSync s m).machines m).online = (s.machines m).online := by
      unfold doKillSync; simp [updMachine_same]
    have hms1 : let a1 := if ((doKillSync s m).machines m).online then
          ((doKillSync s m).machines m).acceptedSheets.foldl (fun acc (other, rs) =>
            if other == m || (findRemoteSheet acc.seenSheets other).isNone then acc
            else match rs with | .forgotten _ => acc | .active sheet => receiveLandedFromSheet {} (doKillSync s m).dag m acc sheet false) ((doKillSync s m).machines m)
          else (doKillSync s m).machines m
      let b1 := if (s.machines m).online then
          (s.machines m).acceptedSheets.foldl (fun acc (other, rs) =>
            if other == m || (findRemoteSheet acc.seenSheets other).isNone then acc
            else match rs with | .forgotten _ => acc | .active sheet => receiveLandedFromSheet {} s.dag m acc sheet false) (s.machines m)
          else s.machines m
      a1.main = b1.main ∧ a1.changes = b1.changes ∧ a1.knownVersions = b1.knownVersions ∧
      a1.seenSheets = b1.seenSheets ∧ a1.acceptedSheets = b1.acceptedSheets ∧
      a1.sync.lastShared = none := by
      dsimp only [doKillSync]; simp only [updMachine_same]
      cases (s.machines m).online
      · simp only [Bool.false_eq_true, ↓reduceIte]; exact ⟨rfl, rfl, rfl, rfl, rfl, rfl⟩
      · simp only [↓reduceIte]
        have hp := hpreEq (s.machines m).acceptedSheets ((doKillSync s m).machines m) (s.machines m)
          hkillMeta.1 hkillMeta.2.1 hkillMeta.2.2.1 hkillMeta.2.2.2.1 hkillMeta.2.2.2.2.1
        dsimp only [doKillSync] at hp; simp only [updMachine_same] at hp
        exact ⟨hp.1, hp.2.1, hp.2.2.1, hp.2.2.2.1, hp.2.2.2.2.1, congrArg SyncTmp.lastShared hp.2.2.2.2.2.1⟩
    refine ⟨by simp [hms1.2.1], fun i h1 h2 hcl => ?_⟩
    simp only [List.getElem_map] at hcl ⊢
    rw [← hms1.2.1] at h2 ⊢
    exact hcloseMono _ _ _ hms1.1 hms1.2.2.1 hms1.2.2.2.1 hms1.2.2.2.2.1 hms1.2.2.2.2.2 hcl

end Multi
