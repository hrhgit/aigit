import AigitFormal.Multi.Kernel

/-!
# Multi-machine protocol: trunk sync micro-steps and status sheet construction (Round 2)

Implements Steps 1–4b of a sync round:
* `acceptRemoteSheet` & `inspectSelfSheet` (F-04 seq-monotonic `.forgotten`, F-06 `site` check).
* `doSyncAsk` & `doSyncPull` (persistent `seenSheets` vs `acceptedSheets`, F-21).
* `rollbackLostRace` & `doSyncComputeMerge` (Rule 1 rollback-based `抢输`, Rule 7 `pre-land`
  blocking, legacy `revertWithBlockers` under `cfg.oneByOneRevert`).
* `buildStatusSheetAt` / `buildStatusSheet` / `rebuildMachineVersionRefs` (Rule 5 new shape).
* `doSyncPush` (fast-forward trunk push + `--force-with-lease` CAS on status sheet, F-06).
* `doSyncAdvanceLocal` (`advance` with `shared = true`).
-/

namespace Multi

/-! ## Status sheet acceptance and self-manifest classification -/

/-- Accept a remote status sheet for `other` into persistent `acceptedSheets`, honoring strict
`seq` monotonicity for BOTH `.active` and `.forgotten` sheets (F-04) unless `cfg.ignoreSheetSeq`. -/
def acceptRemoteSheet (cfg : Cfg) (accepted : List (MachineId × RemoteSheet))
    (other : MachineId) (rs : RemoteSheet) : List (MachineId × RemoteSheet) :=
  if cfg.ignoreSheetSeq then
    upsertRemoteSheet accepted other rs
  else
    match findRemoteSheet accepted other with
    | none => upsertRemoteSheet accepted other rs
    | some old =>
      if old.seq < rs.seq then upsertRemoteSheet accepted other rs
      else accepted

/-- Inspect `remote.sheets[m]` against `m`'s `site` and `forgotten` status (matching
`aigit-pro/aigit-multi/src/identity.rs`). Returns `(ms', canProceed)`. -/
def inspectSelfSheet (cfg : Cfg) (s : State) (m : MachineId) (ms : MachineState) :
    MachineState × Bool :=
  let rSelf := findRemoteSheet s.remote.sheets m
  match rSelf with
  | none =>
    ({ ms with selfSheetSeen := none }, true)
  | some (.forgotten fSeq) =>
    ({ ms with forgotten := true
               sheetSeq := max ms.sheetSeq fSeq
               selfSheetSeen := some (.forgotten fSeq) }, false)
  | some (.active sh) =>
    if !cfg.ignoreSiteAndCas && sh.site != ms.site then
      ({ ms with dupMachine := true, selfSheetSeen := some (.active sh) }, false)
    else
      ({ ms with sheetSeq := max ms.sheetSeq sh.seq
                 selfSheetSeen := some (.active sh) }, true)

/-! ## Steps 1–4b: Ask, Pull, ComputeMerge (`抢输`), Push, AdvanceLocal -/

/-- Step 1 (Ask): check remote reachability, `forgotten`, and `duplicate_machine` (F-06). -/
def doSyncAsk (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if !ms.online || ms.forgotten || ms.dupMachine then s
  else
    let (ms', _) := inspectSelfSheet cfg s m ms
    { s with machines := updMachine s.machines m ms' }

/-- Step 2 (Pull): inspect own remote sheet (recovering `seq` if lost, detecting `forgotten` or
`dupMachine`), update persistent `seenSheets` (exact remote peer presence) and `acceptedSheets`
(seq-monotonic high-water copy), and pull `remote.shared` into `sync.lastShared`. -/
def doSyncPull (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if !ms.online || ms.forgotten || ms.dupMachine then s
  else
    let (ms1, ok) := inspectSelfSheet cfg s m ms
    if !ok then
      { s with machines := updMachine s.machines m ms1 }
    else
      let seen' := s.remote.sheets.filter fun (other, _) => other != m
      let accepted' := s.remote.sheets.foldl (fun acc (other, rs) =>
        if other == m then acc else acceptRemoteSheet cfg acc other rs) ms1.acceptedSheets
      let sharedChanged := ms1.sync.lastShared != s.remote.shared
      let sync' : SyncTmp := {
        lastShared     := s.remote.shared
        pendingMerge   := if sharedChanged then none else ms1.sync.pendingMerge
        mainConflict   := if sharedChanged then false else ms1.sync.mainConflict
        preLandBlocked := if sharedChanged then false else ms1.sync.preLandBlocked
        rolledBackOnce := if sharedChanged then false else ms1.sync.rolledBackOnce
      }
      let ms2 := { ms1 with seenSheets := seen', acceptedSheets := accepted', sync := sync' }
      { s with machines := updMachine s.machines m ms2 }

/-- Legacy one-by-one lost-race revert (`cfg.oneByOneRevert = true`), retained strictly to
reproduce review Path 3a & Path 3b deadlocks in `CounterRound2.lean`. -/
def revertWithBlockers (cfg : Cfg) (s : State) (m : MachineId) (locals : List CommitId) :
    Nat → CommitId → State
  | 0, _ =>
    let ms := s.machines m
    let ms' := { ms with sync := { ms.sync with mainConflict := true, pendingMerge := none } }
    { s with machines := updMachine s.machines m ms' }
  | fuel + 1, target =>
    match kernelRevertLanding cfg s m target (some m) with
    | .ok s' =>
      let ms' := s'.machines m
      let ms'' := { ms' with sync := { ms'.sync with pendingMerge := none, mainConflict := false, preLandBlocked := false } }
      { s' with machines := updMachine s'.machines m ms'' }
    | .preLandBlocked =>
      let ms := s.machines m
      let ms' := { ms with sync := { ms.sync with preLandBlocked := true, pendingMerge := none, mainConflict := false } }
      { s with machines := updMachine s.machines m ms' }
    | .noop =>
      let ms := s.machines m
      let ms' := { ms with sync := { ms.sync with mainConflict := true, pendingMerge := none } }
      { s with machines := updMachine s.machines m ms' }
    | .conflict blockFiles =>
      let laterBlockers := locals.filter fun c =>
        decide (target < c) && listsIntersect (commitChangedFiles s.dag c) blockFiles
      match laterBlockers.getLast? with
      | some nextTarget => revertWithBlockers cfg s m locals fuel nextTarget
      | none =>
        let ms := s.machines m
        let ms' := { ms with sync := { ms.sync with mainConflict := true, pendingMerge := none } }
        { s with machines := updMachine s.machines m ms' }

/-- Rollback-based lost-race step (Rule 1 & Rule 7): pick earliest local-only live landing
touching `cfiles` and roll back to its parent; on second conflict (`rolledBackOnce`) or when no
landing hits, roll back to fork `mb`. Stops with `mainConflict` if any human commit sits in
`(target..ms.main]` or `target` is not on `firstParentChain`, and with `preLandBlocked` if
`pre-land` blocks rollback. -/
def rollbackLostRace (cfg : Cfg) (s : State) (m : MachineId) (sh mb : CommitId)
    (cfiles : List FileId) : State :=
  let ms := s.machines m
  let locals := localOnlyLiveLandings s.dag sh ms.main ms.knownVersions
  let hitting := locals.filter fun c => listsIntersect (commitChangedFiles s.dag c) cfiles
  let candTarget : CommitId :=
    if ms.sync.rolledBackOnce then mb
    else
      match hitting.head? with
      | some earliest =>
        match firstParent s.dag earliest with
        | some lp => lp
        | none    => mb
      | none => mb
  let fpChain := firstParentChain s.dag ms.main
  let targetOpt : Option CommitId :=
    if candTarget != ms.main && fpChain.contains candTarget then some candTarget
    else if mb != ms.main && fpChain.contains mb then some mb
    else none
  match targetOpt with
  | none =>
    let ms' := { ms with sync := { ms.sync with mainConflict := true, pendingMerge := none, preLandBlocked := false } }
    { s with machines := updMachine s.machines m ms' }
  | some target =>
    if hasHumanCommitInSegment s.dag target ms.main then
      let ms' := { ms with sync := { ms.sync with mainConflict := true, pendingMerge := none, preLandBlocked := false } }
      { s with machines := updMachine s.machines m ms' }
    else
      match kernelRollback cfg s m target (some m) with
      | .ok s' =>
        let ms' := s'.machines m
        let ms'' := { ms' with sync := { ms'.sync with
          pendingMerge   := none
          mainConflict   := false
          preLandBlocked := false
          rolledBackOnce := true } }
        { s' with machines := updMachine s'.machines m ms'' }
      | .preLandBlocked =>
        let ms' := { ms with sync := { ms.sync with preLandBlocked := true, pendingMerge := none, mainConflict := false } }
        { s with machines := updMachine s.machines m ms' }
      | .noop =>
        let ms' := { ms with sync := { ms.sync with mainConflict := true, pendingMerge := none, preLandBlocked := false } }
        { s with machines := updMachine s.machines m ms' }

/-- Step 3 (Trunk / Merge / `抢输`): compare `m.main` with `sync.lastShared`. If diverged and
clean, build merge commit (`p1 = shared`, `p2 = local`) without moving `m.main` yet (unless
`cfg.advanceBeforePush`); if conflicted, run `rollbackLostRace` (or legacy `revertWithBlockers`). -/
def doSyncComputeMerge (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if ms.forgotten || ms.dupMachine then s
  else
    match ms.sync.lastShared with
    | none =>
      let ms' := { ms with sync := { ms.sync with
        pendingMerge := some ms.main, mainConflict := false, preLandBlocked := false, rolledBackOnce := false } }
      { s with machines := updMachine s.machines m ms' }
    | some sh =>
      if ms.main == sh then
        let ms' := { ms with sync := { ms.sync with
          pendingMerge := none, mainConflict := false, preLandBlocked := false, rolledBackOnce := false } }
        { s with machines := updMachine s.machines m ms' }
      else if isAncestor s.dag sh ms.main then
        let ms' := { ms with sync := { ms.sync with
          pendingMerge := some ms.main, mainConflict := false, preLandBlocked := false, rolledBackOnce := false } }
        { s with machines := updMachine s.machines m ms' }
      else if isAncestor s.dag ms.main sh then
        if cfg.keepOwnFirstParent && !(firstParentChain s.dag sh).contains ms.main then
          let node : CommitNode := {
            parents := [ms.main, sh]
            kind    := .merge m
            tree    := treeOf s.dag sh
          }
          let (dag', mc) := internCommit s.dag node
          let ms' := { ms with sync := { ms.sync with
            pendingMerge := some mc, mainConflict := false, preLandBlocked := false, rolledBackOnce := false } }
          { s with dag := dag', machines := updMachine s.machines m ms' }
        else
          let ms' := { ms with sync := { ms.sync with
            pendingMerge := none, mainConflict := false, preLandBlocked := false, rolledBackOnce := false } }
          { s with machines := updMachine s.machines m ms' }
      else
        let mb := mergeBase s.dag sh ms.main
        match merge3Tree (treeOf s.dag mb) (treeOf s.dag sh) (treeOf s.dag ms.main) with
        | .ok mergedTree =>
          let ps := if cfg.keepOwnFirstParent then [ms.main, sh] else [sh, ms.main]
          let node : CommitNode := { parents := ps, kind := .merge m, tree := mergedTree }
          let (dag', mc) := internCommit s.dag node
          if cfg.advanceBeforePush then
            let ms1 := { ms with
              main := mc
              sync := { ms.sync with pendingMerge := some mc, mainConflict := false, preLandBlocked := false, rolledBackOnce := false } }
            let ms2 := reconcileChangesOnMain cfg dag' ms1
            { s with dag := dag', machines := updMachine s.machines m ms2 }
          else
            let ms' := { ms with sync := { ms.sync with
              pendingMerge := some mc, mainConflict := false, preLandBlocked := false, rolledBackOnce := false } }
            { s with dag := dag', machines := updMachine s.machines m ms' }
        | .conflict cfiles =>
          if cfg.oneByOneRevert then
            let locals := localOnlyLiveLandings s.dag sh ms.main ms.knownVersions
            let hitting := locals.filter fun c => listsIntersect (commitChangedFiles s.dag c) cfiles
            match hitting.getLast? with
            | some latestHit => revertWithBlockers cfg s m locals (locals.length + 1) latestHit
            | none =>
              let ms' := { ms with sync := { ms.sync with mainConflict := true, pendingMerge := none } }
              { s with machines := updMachine s.machines m ms' }
          else
            rollbackLostRace cfg s m sh mb cfiles

/-- Build machine `m`'s status sheet in the new shape (`changes` + `landed` + `syncedShared` +
`site` + `seq`, Rule 5 / `docs/multi/remote.md`). -/
def buildStatusSheetAt (cfg : Cfg) (d : Dag) (m : MachineId) (ms : MachineState) (seq : Nat) :
    StatusSheet :=
  let syncedSh := match ms.sync.lastShared with
    | some sh => mergeBase d ms.main sh
    | none    => 0
  let openChanges := ms.changes.filterMap fun e =>
    if e.owner == m && e.closed.isNone then some (e.id, e.latest) else none
  let landedEntries := (reachSet d ms.main).filterMap fun c =>
    match commitLanding d c with
    | some (ch, ver) =>
      match findChange ms.changes ch with
      | some e =>
        if e.owner == m && ms.knownVersions.contains ver then
          let inSynced := isAncestor d c syncedSh
          if cfg.optimisticOmitLanding && !inSynced then none
          else if cfg.keepDaysZero && inSynced then none
          else some { landCommit := c, change := ch, ver := ver }
        else none
      | none => none
    | none => none
  { seq := seq
    site := ms.site
    syncedShared := syncedSh
    main := ms.main
    changes := openChanges
    landed := landedEntries }

def buildStatusSheet (cfg : Cfg) (d : Dag) (m : MachineId) (ms : MachineState) : StatusSheet :=
  buildStatusSheetAt cfg d m ms (ms.sheetSeq + 1)

/-- Rebuild machine `m`'s version refs on the remote from its pushed status sheet (`remote.md:51`:
`changes.*.latest` ∪ `landed.*.ver`). -/
def rebuildMachineVersionRefs (m : MachineId) (sheet : StatusSheet)
    (existing : List VersionRef) : List VersionRef :=
  let others := existing.filter fun vr => vr.owner != m
  let openRefs := sheet.changes.map fun (ch, ver) => { owner := m, change := ch, ver := ver }
  let landedRefs := sheet.landed.map fun le => { owner := m, change := le.change, ver := le.ver }
  (openRefs ++ landedRefs).foldl appendUnique others

/-- Commit that machine `m` will attempt to push to `remote.shared` during `doSyncPush`. -/
def pushTargetOf (s : State) (m : MachineId) : Option CommitId :=
  let ms := s.machines m
  match ms.sync.pendingMerge with
  | some mc => some mc
  | none =>
    match ms.sync.lastShared with
    | none => some ms.main
    | some sh0 =>
      if isAncestor s.dag sh0 ms.main && ms.main != sh0 then some ms.main else none

/-- Step 4 (Push): inspect own remote sheet (`forgotten` / `dupMachine`), push trunk (fast-forward
only), and swap status sheet with `--force-with-lease` CAS (F-06). If CAS fails, status sheet and
version refs are NOT overwritten or deleted. -/
def doSyncPush (cfg : Cfg) (s : State) (m : MachineId) (lostAnswer : Bool) : State :=
  let ms := s.machines m
  if !ms.online || ms.forgotten || ms.dupMachine then s
  else
    let rSelf := findRemoteSheet s.remote.sheets m
    let (ms1, ok) := inspectSelfSheet cfg s m ms
    if !ok then
      { s with machines := updMachine s.machines m ms1 }
    else
      let (shared', lastShared') :=
        match pushTargetOf s m with
        | none => (s.remote.shared, ms.sync.lastShared)
        | some t =>
          let ffOk := match s.remote.shared with
            | none     => true
            | some cur => isAncestor s.dag cur t
          if ffOk then (some t, if lostAnswer then none else some t)
          else (s.remote.shared, ms.sync.lastShared)
      let casOk := cfg.ignoreSiteAndCas || (rSelf == ms.selfSheetSeen)
      if casOk then
        let msForSheet := { ms1 with sync := { ms.sync with lastShared := lastShared', pendingMerge := none } }
        let sheet := buildStatusSheetAt cfg s.dag m msForSheet (ms1.sheetSeq + 1)
        let sheets' := upsertRemoteSheet s.remote.sheets m (.active sheet)
        let vrefs' := rebuildMachineVersionRefs m sheet s.remote.versionRefs
        let ms2 := { msForSheet with
          sheetSeq      := sheet.seq
          selfSheetCopy := some (.active sheet)
          selfSheetSeen := some (.active sheet) }
        { s with
          remote   := { shared := shared', sheets := sheets', versionRefs := vrefs' }
          machines := updMachine s.machines m ms2 }
      else
        let ms2 := { ms1 with sync := { ms.sync with lastShared := lastShared', pendingMerge := none } }
        { s with
          remote   := { s.remote with shared := shared' }
          machines := updMachine s.machines m ms2 }

/-- Step 4b (Advance local trunk): move `m.main` to `sync.lastShared` when `m.main` is an
ancestor of `sync.lastShared` (shared trunk). -/
def doSyncAdvanceLocal (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if ms.forgotten || ms.dupMachine then s
  else
    match ms.sync.lastShared with
    | none => s
    | some sh =>
      if cfg.keepOwnFirstParent && !(firstParentChain s.dag sh).contains ms.main then s
      else kernelAdvanceShared cfg s m sh

end Multi
