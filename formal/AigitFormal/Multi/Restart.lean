import AigitFormal.Multi.NoLoss

/-!
# Multi-machine protocol: Property 5 (`随时被杀不坏`, F-02, F-21, F-27)

Proves `killSync_preserves_persistent`, `sync_revert_not_reenqueued_before_shared`,
`sync_revert_not_reenqueued_before_main_caught_up` (Rule 2 / F-02),
`sync_revert_not_reenqueued_by_other`, `sync_revert_reenqueued_at_most_once`,
`killSync_trunk_steps_idempotent_when_synced`, `killSync_closeRemote_no_extra_close` (F-27),
and `killSync_preserves_stale_sheet_protection` (F-21).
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
    (s'.machines m).main = (s.machines m).main ∧ (s'.machines m).changes = (s.machines m).changes ∧
    (s'.machines m).knownVersions = (s.machines m).knownVersions ∧ (s'.machines m).cachedLandings = (s.machines m).cachedLandings ∧
    (s'.machines m).reqLog = (s.machines m).reqLog ∧ (s'.machines m).site = (s.machines m).site ∧
    (s'.machines m).sheetSeq = (s.machines m).sheetSeq ∧ (s'.machines m).selfSheetCopy = (s.machines m).selfSheetCopy ∧
    (s'.machines m).selfSheetSeen = (s.machines m).selfSheetSeen ∧ (s'.machines m).seenSheets = (s.machines m).seenSheets ∧
    (s'.machines m).acceptedSheets = (s.machines m).acceptedSheets ∧ (s'.machines m).online = (s.machines m).online ∧
    (s'.machines m).forgotten = (s.machines m).forgotten ∧ (s'.machines m).dupMachine = (s.machines m).dupMachine ∧
    (s'.machines m).preLandBlocksRollback = (s.machines m).preLandBlocksRollback ∧ (s'.machines m).sync = SyncTmp.empty := by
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
  rcases hmem with ⟨_, hmem⟩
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
  rcases hmem with ⟨_, hmem⟩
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
    simp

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
    have h0' : (inspectSelfSheet {} s1 m (s1.machines m)).2 = true ∧
        (inspectSelfSheet {} s1 m (s1.machines m)).1.main = (s.machines m).main ∧
        (inspectSelfSheet {} s1 m (s1.machines m)).1.reqLog = (s.machines m).reqLog ∧
        (inspectSelfSheet {} s1 m (s1.machines m)).1.forgotten = false ∧
        (inspectSelfSheet {} s1 m (s1.machines m)).1.dupMachine = false := by
      have hm : (s1.machines m).main = (s.machines m).main := by dsimp [s1, doKillSync]; rw [updMachine_same]
      have hr : (s1.machines m).reqLog = (s.machines m).reqLog := by dsimp [s1, doKillSync]; rw [updMachine_same]
      have hf : (s1.machines m).forgotten = false := by dsimp [s1, doKillSync]; rw [updMachine_same]; exact hnotf
      have hd : (s1.machines m).dupMachine = false := by dsimp [s1, doKillSync]; rw [updMachine_same]; exact hnotd
      exact ⟨h0.1, h0.2.1.trans hm, h0.2.2.2.2.2.1.trans hr, h0.2.2.2.2.2.2.1.trans hf, h0.2.2.2.2.2.2.2.trans hd⟩
    exact h0'
  have hs1g : (!(s1.machines m).online || (s1.machines m).forgotten || (s1.machines m).dupMachine) = false := by
    dsimp only [s1, doKillSync]; simp [updMachine_same, hon, hnotf, hnotd]
  have hs2Dag : s2.dag = s.dag := by
    dsimp only [s2]; unfold doSyncPull
    simp only [hs1g, Bool.false_eq_true, ↓reduceIte, hin.1, Bool.not_true]; rfl
  have hs2Main : (s2.machines m).main = (s.machines m).main := by
    dsimp only [s2]; unfold doSyncPull
    simp only [hs1g, Bool.false_eq_true, ↓reduceIte, hin.1, Bool.not_true, updMachine_same, hin.2.1]
  have hs2Ls : (s2.machines m).sync.lastShared = some sh := by
    dsimp only [s2]; unfold doSyncPull
    simp only [hs1g, Bool.false_eq_true, ↓reduceIte, hin.1, Bool.not_true, updMachine_same]
    exact hrem
  have hs2Req : (s2.machines m).reqLog = (s.machines m).reqLog := by
    dsimp only [s2]; unfold doSyncPull
    simp only [hs1g, Bool.false_eq_true, ↓reduceIte, hin.1, Bool.not_true, updMachine_same, hin.2.2.1]
  have hs2Fg : (s2.machines m).forgotten = false := by
    dsimp only [s2]; unfold doSyncPull
    simp only [hs1g, Bool.false_eq_true, ↓reduceIte, hin.1, Bool.not_true, updMachine_same, hin.2.2.2.1]
  have hs2Dup : (s2.machines m).dupMachine = false := by
    dsimp only [s2]; unfold doSyncPull
    simp only [hs1g, Bool.false_eq_true, ↓reduceIte, hin.1, Bool.not_true, updMachine_same, hin.2.2.2.2]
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
  let s2 := doSyncPull {} s1 m
  have h0 := inspectSelfSheet_ok_of_self (s := s1) (m := m) (fun rs hr => by
    dsimp only [s1, doKillSync] at hr ⊢; rw [updMachine_same]; exact hself rs hr)
  have hs1g : (!(s1.machines m).online || (s1.machines m).forgotten || (s1.machines m).dupMachine) = false := by
    dsimp only [s1, doKillSync]; simp [updMachine_same, hon, hnotf, hnotd]
  have hs1Fields : (s1.machines m).main = sh ∧ (s1.machines m).changes = (s.machines m).changes ∧
      (s1.machines m).knownVersions = (s.machines m).knownVersions ∧
      (s1.machines m).cachedLandings = (s.machines m).cachedLandings ∧
      (s1.machines m).reqLog = (s.machines m).reqLog ∧
      (s1.machines m).forgotten = false ∧ (s1.machines m).dupMachine = false := by
    dsimp only [s1, doKillSync]; simp [updMachine_same, hmain, hnotf, hnotd]
  have hs2SyncDiff : ((inspectSelfSheet {} s1 m (s1.machines m)).1.sync.lastShared != s1.remote.shared) = true := by
    have hnone : (inspectSelfSheet {} s1 m (s1.machines m)).1.sync.lastShared = none := by
      unfold inspectSelfSheet; dsimp only
      cases hf : findRemoteSheet s1.remote.sheets m with
      | none => dsimp only [s1, doKillSync]; simp [updMachine_same, SyncTmp.empty]
      | some rs =>
        have hself1 : ∃ sh0, rs = .active sh0 ∧ sh0.site = (s1.machines m).site := by
          dsimp only [s1, doKillSync] at hf ⊢; rw [updMachine_same]; exact hself rs hf
        rcases hself1 with ⟨sh0, rfl, hsite⟩
        simp only [hsite, bne_self_eq_false, Bool.and_false, Bool.false_eq_true, ↓reduceIte]
        dsimp only [s1, doKillSync]; simp [updMachine_same, SyncTmp.empty]
    rw [hnone]; change (none != s.remote.shared) = true; rw [hrem]; rfl
  have hs2Props : s2.dag = s.dag ∧ s2.remote = s.remote ∧
      (∀ m', m' ≠ m → s2.machines m' = s.machines m') ∧
      (s2.machines m).main = sh ∧ (s2.machines m).changes = (s.machines m).changes ∧
      (s2.machines m).knownVersions = (s.machines m).knownVersions ∧
      (s2.machines m).cachedLandings = (s.machines m).cachedLandings ∧
      (s2.machines m).reqLog = (s.machines m).reqLog ∧
      (s2.machines m).forgotten = false ∧ (s2.machines m).dupMachine = false ∧
      (s2.machines m).sync.lastShared = some sh ∧ (s2.machines m).sync.pendingMerge = none ∧
      (s2.machines m).sync.mainConflict = false ∧ (s2.machines m).sync.preLandBlocked = false := by
    dsimp only [s2]; unfold doSyncPull
    simp only [hs1g, Bool.false_eq_true, ↓reduceIte, h0.1, Bool.not_true, updMachine_same, hs2SyncDiff]
    refine ⟨rfl, rfl, (fun m' hne => by rw [updMachine_other hne]; dsimp only [s1, doKillSync]; exact updMachine_other hne),
      h0.2.1.trans hs1Fields.1, h0.2.2.1.trans hs1Fields.2.1, h0.2.2.2.1.trans hs1Fields.2.2.1,
      h0.2.2.2.2.1.trans hs1Fields.2.2.2.1, h0.2.2.2.2.2.1.trans hs1Fields.2.2.2.2.1,
      h0.2.2.2.2.2.2.1.trans hs1Fields.2.2.2.2.2.1, h0.2.2.2.2.2.2.2.trans hs1Fields.2.2.2.2.2.2,
      ?_, trivial, trivial, trivial⟩
    exact hrem
  have hs2Rb : (s2.machines m).sync.rolledBackOnce = false := by
    dsimp only [s2]; unfold doSyncPull
    simp only [hs1g, Bool.false_eq_true, ↓reduceIte, h0.1, Bool.not_true, updMachine_same, hs2SyncDiff]
  have hcm : doSyncComputeMerge {} s2 m = s2 := by
    unfold doSyncComputeMerge
    have hme : ((s2.machines m).main == sh) = true := beq_iff_eq.mpr hs2Props.2.2.2.1
    simp only [hs2Props.2.2.2.2.2.2.2.2.1, hs2Props.2.2.2.2.2.2.2.2.2.1,
      hs2Props.2.2.2.2.2.2.2.2.2.2.1, hme, Bool.or_false, Bool.false_eq_true, ↓reduceIte]
    cases hs2 : s2 with
    | mk d ms r =>
      dsimp only; congr 1; funext m'
      by_cases hmeq : m' = m
      · subst hmeq; rw [updMachine_same]
        cases hms : ms m' with
        | mk _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ sy =>
          cases sy with
          | mk ls pm mc plb rbo =>
            have h1 := hs2Props.2.2.2.2.2.2.2.2.1; rw [hs2] at h1; dsimp only at h1; rw [hms] at h1
            have h2 := hs2Props.2.2.2.2.2.2.2.2.2.1; rw [hs2] at h2; dsimp only at h2; rw [hms] at h2
            have h3 := hs2Props.2.2.2.2.2.2.2.2.2.2.1; rw [hs2] at h3; dsimp only at h3; rw [hms] at h3
            have h4 := hs2Props.2.2.2.2.2.2.2.2.2.2.2.1; rw [hs2] at h4; dsimp only at h4; rw [hms] at h4
            have h5 := hs2Props.2.2.2.2.2.2.2.2.2.2.2.2.1; rw [hs2] at h5; dsimp only at h5; rw [hms] at h5
            have h6 := hs2Props.2.2.2.2.2.2.2.2.2.2.2.2.2; rw [hs2] at h6; dsimp only at h6; rw [hms] at h6
            have h7 := hs2Rb; rw [hs2] at h7; dsimp only at h7; rw [hms] at h7
            dsimp only at h1 h2 h3 h4 h5 h6 h7; subst h1 h2 h3 h4 h5 h6 h7; rfl
      · exact updMachine_other hmeq
  have hadv : doSyncAdvanceLocal {} s2 m = s2 := by
    unfold doSyncAdvanceLocal kernelAdvanceShared
    simp only [hs2Props.2.2.2.2.2.2.2.2.1, hs2Props.2.2.2.2.2.2.2.2.2.1,
      hs2Props.2.2.2.2.2.2.2.2.2.2.1, hs2Props.2.2.2.1, hs2Props.1, beq_self_eq_true,
      Bool.or_false, Bool.true_or, Bool.false_and, Bool.false_eq_true, ↓reduceIte]
  have hrunEq : run {} s [.killSync m, .syncPull m, .syncComputeMerge m, .syncAdvanceLocal m] = s2 := by
    change doSyncAdvanceLocal {} (doSyncComputeMerge {} s2 m) m = s2
    rw [hcm, hadv]
  dsimp only; rw [hrunEq]
  exact ⟨hs2Props.1, hs2Props.2.1, hs2Props.2.2.1, hs2Props.2.2.2.1, hs2Props.2.2.2.2.1,
    hs2Props.2.2.2.2.2.1, hs2Props.2.2.2.2.2.2.1, hs2Props.2.2.2.2.2.2.2.1,
    hs2Props.2.2.2.2.2.2.2.2.2.2.1, hs2Props.2.2.2.2.2.2.2.2.2.2.2.1,
    hs2Props.2.2.2.2.2.2.2.2.2.2.2.2.1, hs2Props.2.2.2.2.2.2.2.2.2.2.2.2.2⟩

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
      unfold receiveOneVersion; dsimp only
      cases commitVersionInfo s.dag ver with
      | none => exact ⟨hma, hch, hkv, hse, hac, rfl, rfl⟩
      | some info =>
        dsimp only; rw [hma, hch, hkv]
        cases h1 : (info.2.2.1 == m || !isAncestor s.dag info.2.2.2 b.main) with
        | true => simp [hma, hch, hkv, hse, hac]
        | false =>
          simp only [Bool.false_eq_true, ↓reduceIte]
          cases findChange b.changes info.1 with
          | none =>
            dsimp only [reconcileChangesOnMain]
            exact ⟨rfl, rfl, rfl, hse, hac, rfl, rfl⟩
          | some e =>
            dsimp only
            cases hcl : e.closed.isSome with
            | true => simp [hma, hch, hkv, hse, hac]
            | false =>
              simp only [Bool.false_eq_true, ↓reduceIte]
              cases h2 : b.knownVersions.contains ver with
              | true => simp [hma, hch, hkv, hse, hac]
              | false =>
                simp only [Bool.false_eq_true, ↓reduceIte]
                dsimp only [reconcileChangesOnMain]
                exact ⟨rfl, rfl, rfl, hse, hac, rfl, rfl⟩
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
    · rename_i hng
      split
      · rename_i h1; exact absurd h1 hng
      · rw [hma, hkv, hse, hac, hlsNone] at hcl
        cases hseen : findRemoteSheet b.seenSheets e.owner with
        | none => rw [hseen] at hcl; exact hcl
        | some _ =>
          rw [hseen] at hcl
          cases hacc : findRemoteSheet b.acceptedSheets e.owner with
          | none => rw [hacc] at hcl; exact hcl
          | some rs =>
            rw [hacc] at hcl
            cases rs with
            | forgotten _ => rfl
            | active sheet =>
              dsimp only at hcl ⊢
              split at hcl
              · split
                · exact hcl
                · rename_i h1 h2; exact absurd h1 h2
              · rename_i hnc
                split
                · rename_i h1; exact absurd h1 hnc
                · cases hemp : (sheet.landed.filter (fun le => le.change == e.id)).isEmpty with
                  | true =>
                    simp only [hemp, ↓reduceIte, Bool.not_false, Bool.or_true, Bool.true_or] at hcl
                    have : e.closed.isSome = false := by cases h0 : e.closed.isSome; rfl; simp [h0] at hng
                    rw [this] at hcl; cases hcl
                  | false =>
                    simp only [hemp, Bool.false_eq_true, ↓reduceIte] at hcl ⊢
                    cases hall : (sheet.landed.filter (fun le => le.change == e.id)).all (fun le => isAncestor s.dag le.landCommit b.main) with
                    | false => simp only [hall, Bool.not_false, ↓reduceIte] at hcl ⊢; exact hcl
                    | true =>
                      simp only [hall, Bool.not_true, Bool.false_eq_true, ↓reduceIte] at hcl ⊢
                      cases hlive : (sheet.landed.filter (fun le => le.change == e.id)).any (fun le =>
                          isCommitLive s.dag b.main le.landCommit && b.knownVersions.contains le.ver &&
                          liveVersion false s.dag b.main e.id le.ver) with
                      | true => simp only [hlive, ↓reduceIte] at hcl ⊢; exact hcl
                      | false =>
                        simp only [hlive, Bool.false_eq_true, ↓reduceIte] at hcl ⊢
                        cases hclv : (sheet.landed.filter (fun le => le.change == e.id)).any (fun le =>
                            isCommitLive s.dag b.main le.landCommit && !b.knownVersions.contains le.ver) with
                        | true => simp only [hclv, ↓reduceIte] at hcl ⊢; exact hcl
                        | false =>
                          simp only [hclv, Bool.false_eq_true, ↓reduceIte, Bool.not_false, Bool.or_true, Bool.true_or] at hcl
                          have : e.closed.isSome = false := by cases h0 : e.closed.isSome; rfl; simp [h0] at hng
                          rw [this] at hcl; cases hcl
  dsimp only; unfold doSyncCloseRemote
  by_cases hfg : ((s.machines m).forgotten || (s.machines m).dupMachine) = true
  · have hfgK : (((doKillSync s m).machines m).forgotten || ((doKillSync s m).machines m).dupMachine) = true := by
      unfold doKillSync; simp [updMachine_same, hfg]
    simp only [hfg, hfgK, ↓reduceIte]
    unfold doKillSync; simp only [updMachine_same]
    exact ⟨trivial, fun _ _ _ h => h⟩
  · have hfgK : (((doKillSync s m).machines m).forgotten || ((doKillSync s m).machines m).dupMachine) = false := by
      unfold doKillSync; simp [updMachine_same, hfg]
    simp only [hfg, hfgK, Bool.false_eq_true, ↓reduceIte, updMachine_same]
    let a0 : MachineState := (doKillSync s m).machines m
    let b0 : MachineState := s.machines m
    let stepR : MachineState → MachineId × RemoteSheet → MachineState := fun acc x =>
      if x.1 == m || (findRemoteSheet acc.seenSheets x.1).isNone then acc
      else match x.2 with
        | .forgotten _ => acc
        | .active sheet => receiveLandedFromSheet {} s.dag m acc sheet false
    let a1 : MachineState := if a0.online then a0.acceptedSheets.foldl stepR a0 else a0
    let b1 : MachineState := if b0.online then b0.acceptedSheets.foldl stepR b0 else b0
    have hkillMeta : a0.main = b0.main ∧ a0.changes = b0.changes ∧ a0.knownVersions = b0.knownVersions ∧
        a0.seenSheets = b0.seenSheets ∧ a0.acceptedSheets = b0.acceptedSheets ∧
        a0.online = b0.online ∧ a0.sync.lastShared = none := by
      dsimp only [a0, b0, doKillSync]; simp [updMachine_same, SyncTmp.empty]
    have hms1 : a1.main = b1.main ∧ a1.changes = b1.changes ∧ a1.knownVersions = b1.knownVersions ∧
        a1.seenSheets = b1.seenSheets ∧ a1.acceptedSheets = b1.acceptedSheets ∧
        a1.sync.lastShared = none := by
      dsimp only [a1, b1]
      rw [hkillMeta.2.2.2.2.2.1, hkillMeta.2.2.2.2.1]
      cases b0.online
      · simp only [Bool.false_eq_true, ↓reduceIte]
        exact ⟨hkillMeta.1, hkillMeta.2.1, hkillMeta.2.2.1, hkillMeta.2.2.2.1,
               hkillMeta.2.2.2.2.1, hkillMeta.2.2.2.2.2.2⟩
      · simp only [↓reduceIte]
        have hp := hpreEq b0.acceptedSheets a0 b0
          hkillMeta.1 hkillMeta.2.1 hkillMeta.2.2.1 hkillMeta.2.2.2.1 hkillMeta.2.2.2.2.1
        exact ⟨hp.1, hp.2.1, hp.2.2.1, hp.2.2.2.1, hp.2.2.2.2.1,
               (congrArg SyncTmp.lastShared hp.2.2.2.2.2.1).trans hkillMeta.2.2.2.2.2.2⟩
    change (a1.changes.map (closeOneChange {} (doKillSync s m) m a1)).length =
        (b1.changes.map (closeOneChange {} s m b1)).length ∧
      ∀ i (h1 : i < (a1.changes.map (closeOneChange {} (doKillSync s m) m a1)).length)
          (h2 : i < (b1.changes.map (closeOneChange {} s m b1)).length),
        ((a1.changes.map (closeOneChange {} (doKillSync s m) m a1))[i]'h1).closed.isSome = true →
        ((b1.changes.map (closeOneChange {} s m b1))[i]'h2).closed.isSome = true
    refine ⟨by simp only [List.length_map, hms1.2.1], fun i h1 h2 hcl => ?_⟩
    simp only [List.getElem_map] at hcl ⊢
    have heEq : a1.changes[i]'(by rw [List.length_map] at h1; exact h1) =
        b1.changes[i]'(by rw [List.length_map] at h2; exact h2) := by
      have hc := hms1.2.1
      generalize a1.changes = l1 at hc h1 ⊢
      generalize b1.changes = l2 at hc h2 ⊢
      subst hc; rfl
    rw [heEq] at hcl
    exact hcloseMono a1 b1 _ hms1.1 hms1.2.2.1 hms1.2.2.2.1 hms1.2.2.2.2.1 hms1.2.2.2.2.2 hcl

/-- **F-21 persistent stale-sheet protection**: killing `aigit-multi` (`doKillSync`) preserves
`acceptedSheets`, so a stale remote sheet delivered after a crash (`rs.seq ≤ cur.seq`) is STILL
ignored and cannot overwrite `acceptedSheets`. -/
theorem killSync_preserves_stale_sheet_protection (s : State) (m other : MachineId)
    {cur rs : RemoteSheet}
    (hcur : findRemoteSheet (s.machines m).acceptedSheets other = some cur)
    (hle : rs.seq ≤ cur.seq) :
    ((doDeliverStaleSheet {} (doKillSync s m) m other rs).machines m).acceptedSheets =
    (s.machines m).acceptedSheets := by
  unfold doDeliverStaleSheet doKillSync; dsimp only
  simp only [updMachine_same]
  split
  · simp [updMachine_same]
  · simp only [updMachine_same]
    unfold acceptRemoteSheet
    rw [hcur]; dsimp only
    simp [Nat.not_lt.mpr hle]

end Multi
