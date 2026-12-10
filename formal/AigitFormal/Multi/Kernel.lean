import AigitFormal.Multi.History

/-!
# Multi-machine protocol: local center kernel operations (Round 2)

Matches the real `crates/aigit-core` kernel (`docs/plugins/multi-machine.md`,
`crates/aigit-core/src/publish/mod.rs`, `store/history.rs`, `store/history_batch.rs`,
`queue/rollback.rs`, `queue/candidate.rs`, `advance.rs`):

* **Landing does NOT close changes** (Rule 4 / F-10): `reconcileChangesOnMain` only recomputes
  `cachedLandings` and reopens `landed`-closed changes when no live landing remains; closing as
  `.landed` is a separate workdir action (`doLocalClose m ch .landed`).
* **Unified commit-level revert** (Rule 3 / F-20): `kernelRevertLanding` checks only commit-level
  `isCommitLive`, identically for human and legacy sync reverts.
* **Unified rollback** (Rule 1 / F-08): `kernelRollback` restores `target`'s tree in one commit
  carrying all commit-live landings in `(target..main]` as `Aigit-Revert` trailers, requiring
  `target` on `firstParentChain`, identically for human and sync rollbacks.
* **`pre-land` gating** (Rule 7 / F-07): `preLandBlocksRollback` can block `kernelRollback` and
  `kernelRevertLanding`.
-/

namespace Multi

/-! ## Collection helpers -/

def appendUnique [BEq α] (xs : List α) (x : α) : List α :=
  if xs.contains x then xs else xs ++ [x]

def findChange (cs : List ChangeEntry) (ch : ChangeId) : Option ChangeEntry :=
  cs.find? (fun e => e.id == ch)

def upsertChange (cs : List ChangeEntry) (entry : ChangeEntry) : List ChangeEntry :=
  match cs with
  | [] => [entry]
  | e :: rest =>
    if e.id == entry.id then entry :: rest
    else e :: upsertChange rest entry

def findRemoteSheet (sheets : List (MachineId × RemoteSheet)) (m : MachineId) :
    Option RemoteSheet :=
  (sheets.find? (fun p => p.1 == m)).map (·.2)

def upsertRemoteSheet (sheets : List (MachineId × RemoteSheet)) (m : MachineId)
    (rs : RemoteSheet) : List (MachineId × RemoteSheet) :=
  match sheets with
  | [] => [(m, rs)]
  | (k, v) :: rest =>
    if k == m then (m, rs) :: rest
    else (k, v) :: upsertRemoteSheet rest m rs

def listsIntersect [BEq α] (xs ys : List α) : Bool :=
  xs.any (fun x => ys.contains x)

/-! ## Outcomes of kernel revert and rollback requests -/

inductive RevertRes where
  | ok (s : State)
  | conflict (files : List FileId)
  | preLandBlocked
  | noop

inductive RollbackRes where
  | ok (s : State)
  | preLandBlocked
  | noop

/-! ## Local center kernel operations -/

/-- Recompute `cachedLandings` from `ms.main` and `ms.knownVersions`, and reopen `landed`-closed
changes whose landing is no longer live. Does NOT auto-close open changes (Rule 4 / F-10). -/
def reconcileChangesOnMain (cfg : Cfg) (d : Dag) (ms : MachineState) :
    MachineState :=
  let landings := computeLandings cfg.naiveDoubleLandRevert d ms.main ms.knownVersions
  let changes' := ms.changes.map fun e =>
    match e.closed with
    | none => e
    | some .landed =>
      let nowLive :=
        if cfg.literalCloseOnlyKnown then
          landings.any fun r => r.change == e.id && r.live
        else
          changeHasAnyTrunkLiveLanding cfg.naiveDoubleLandRevert d ms.main e.id
      if !nowLive then { e with closed := none } else e
    | some .closed => e
  { ms with cachedLandings := landings, changes := changes' }

/-- Publish a new version locally on machine `m` (rejects already-closed changes, Rule 4). -/
def doLocalPublish (cfg : Cfg) (s : State) (m : MachineId) (ch : ChangeId) (base : CommitId)
    (edits : List (FileId × Val)) : State :=
  let ms := s.machines m
  if !isAncestor s.dag base ms.main then s
  else
    let newTree := applyEdits (treeOf s.dag base) edits
    match findChange ms.changes ch with
    | none =>
      let node : CommitNode := { parents := [base], kind := .version ch 1 m, tree := newTree }
      let (dag', verId) := internCommit s.dag node
      let e : ChangeEntry := { id := ch, owner := m, closed := none, latest := verId, nextVerSeq := 1 }
      let ms' := reconcileChangesOnMain cfg dag'
        { ms with changes := upsertChange ms.changes e
                  knownVersions := appendUnique ms.knownVersions verId }
      { s with dag := dag', machines := updMachine s.machines m ms' }
    | some e =>
      if e.owner != m || e.closed.isSome then s
      else
        let seq' := e.nextVerSeq + 1
        let node : CommitNode := { parents := [base], kind := .version ch seq' m, tree := newTree }
        let (dag', verId) := internCommit s.dag node
        let e' := { e with latest := verId, nextVerSeq := seq' }
        let ms' := reconcileChangesOnMain cfg dag'
          { ms with changes := upsertChange ms.changes e'
                    knownVersions := appendUnique ms.knownVersions verId }
        { s with dag := dag', machines := updMachine s.machines m ms' }

/-- Explicitly close an open change on machine `m` (`reason = .landed` by owning workdir after
landing, matching `crates/aigit/src/workdir/done.rs`; or `reason = .closed` on any machine). -/
def doLocalClose (cfg : Cfg) (s : State) (m : MachineId) (ch : ChangeId)
    (reason : CloseReason) : State :=
  let ms := s.machines m
  match findChange ms.changes ch with
  | some e =>
    if e.closed.isSome then s
    else if reason == .landed &&
        (e.owner != m || !changeHasLiveLanding cfg.naiveDoubleLandRevert s.dag ms.main ms.knownVersions ch) then
      s
    else
      let ms' := { ms with changes := upsertChange ms.changes { e with closed := some reason } }
      { s with machines := updMachine s.machines m ms' }
  | none => s

/-- Simplified local landing request (`enqueue land ver`): merges cleanly → lands immediately
without closing the change; conflicts → rejected and recorded in `reqLog`. -/
def kernelLandVersion (cfg : Cfg) (s : State) (m : MachineId) (ver : CommitId) : State :=
  let ms := s.machines m
  if !ms.knownVersions.contains ver then s
  else
    match commitVersionInfo s.dag ver with
    | none => s
    | some (ch, verSeq, _, base) =>
      match findChange ms.changes ch with
      | none => s
      | some e =>
        if liveVersion cfg.naiveDoubleLandRevert s.dag ms.main ch ver then
          s
        else if e.closed.isSome then
          s
        else
          let hasNewerLive :=
            (computeLandings cfg.naiveDoubleLandRevert s.dag ms.main ms.knownVersions).any fun r =>
              r.change == ch && r.live &&
              match commitVersionInfo s.dag r.ver with
              | some (_, rSeq, _, _) => decide (verSeq < rSeq)
              | none => false
          if hasNewerLive then
            s
          else if ms.reqLog.any (fun r => r.ver == ver && r.mainAt == ms.main &&
              (r.outcome == .rejectedConflict || r.outcome == .noop)) then
            s
          else
            match merge3Tree (treeOf s.dag base) (treeOf s.dag ver) (treeOf s.dag ms.main) with
            | .conflict _ =>
              let rec' : ReqRecord := { ver := ver, mainAt := ms.main, outcome := .rejectedConflict }
              let ms' := { ms with reqLog := ms.reqLog ++ [rec'] }
              { s with machines := updMachine s.machines m ms' }
            | .ok mergedTree =>
              if mergedTree == treeOf s.dag ms.main then
                let rec' : ReqRecord := { ver := ver, mainAt := ms.main, outcome := .noop }
                let ms' := { ms with reqLog := ms.reqLog ++ [rec'] }
                { s with machines := updMachine s.machines m ms' }
              else
                let node : CommitNode := {
                  parents := [ms.main]
                  kind    := .land ch ver m
                  tree    := mergedTree
                }
                let (dag', landId) := internCommit s.dag node
                let rec' : ReqRecord := { ver := ver, mainAt := ms.main, outcome := .landed landId }
                let ms1 := { ms with main := landId, reqLog := ms.reqLog ++ [rec'] }
                let ms2 := reconcileChangesOnMain cfg dag' ms1
                { s with dag := dag', machines := updMachine s.machines m ms2 }

/-- Revert a commit-live landing commit `landCommit` on machine `m` (Rule 3: unified commit-level
check for human and sync alike; Rule 7: gated by `preLandBlocksRollback`). -/
def kernelRevertLanding (cfg : Cfg) (s : State) (m : MachineId) (landCommit : CommitId)
    (syncBy : Option MachineId) : RevertRes :=
  let ms := s.machines m
  match commitLanding s.dag landCommit, firstParent s.dag landCommit with
  | some (_, ver), some lp =>
    if !ms.knownVersions.contains ver then .noop
    else if !isCommitLive s.dag ms.main landCommit then .noop
    else if ms.preLandBlocksRollback then .preLandBlocked
    else
      match merge3Tree (treeOf s.dag landCommit) (treeOf s.dag lp) (treeOf s.dag ms.main) with
      | .conflict files => .conflict files
      | .ok revertedTree =>
        let node : CommitNode := {
          parents := [ms.main]
          kind    := .revert landCommit syncBy
          tree    := revertedTree
        }
        let (dag', revId) := internCommit s.dag node
        let ms1 := { ms with main := revId }
        let ms2 := reconcileChangesOnMain cfg dag' ms1
        .ok { s with dag := dag', machines := updMachine s.machines m ms2 }
  | _, _ => .noop

/-- Roll back `m.main` to earlier first-parent commit `target` (`enqueue to`), restoring
`treeOf s.dag target` and marking every commit-live known landing in `(target..m.main]` as
reverted in a single commit (Rule 1 & Rule 7). Same request for human and sync alike. -/
def kernelRollback (cfg : Cfg) (s : State) (m : MachineId) (target : CommitId)
    (syncBy : Option MachineId) : RollbackRes :=
  let ms := s.machines m
  if target == ms.main || !(firstParentChain s.dag ms.main).contains target then
    .noop
  else if ms.preLandBlocksRollback then
    .preLandBlocked
  else
    let reverts := rollbackTargets s.dag ms.main ms.knownVersions target
    let targetTree := treeOf s.dag target
    if targetTree == treeOf s.dag ms.main && reverts.isEmpty then
      .noop
    else
      let node : CommitNode := {
        parents := [ms.main]
        kind    := .rollback target reverts syncBy
        tree    := targetTree
      }
      let (dag', rbId) := internCommit s.dag node
      let ms1 := { ms with main := rbId }
      let ms2 := reconcileChangesOnMain cfg dag' ms1
      .ok { s with dag := dag', machines := updMachine s.machines m ms2 }

/-- Plain git commit on machine `m`'s `main` branch (`docs/multi/trunk.md`). -/
def doLocalGitCommit (cfg : Cfg) (s : State) (m : MachineId) (tag : Nat)
    (edits : List (FileId × Val)) : State :=
  let ms := s.machines m
  let newTree := applyEdits (treeOf s.dag ms.main) edits
  let node : CommitNode := { parents := [ms.main], kind := .git m tag none, tree := newTree }
  let (dag', gid) := internCommit s.dag node
  let ms1 := { ms with main := gid }
  let ms2 := reconcileChangesOnMain cfg dag' ms1
  { s with dag := dag', machines := updMachine s.machines m ms2 }

/-- Kernel `advance` with `shared = true`: moves `m.main` directly to any descendant `target`
without creating a merge commit, recomputing landing records from trunk history. -/
def kernelAdvanceShared (cfg : Cfg) (s : State) (m : MachineId) (target : CommitId) : State :=
  let ms := s.machines m
  if ms.main == target || !isAncestor s.dag ms.main target then s
  else
    let ms1 := { ms with main := target }
    let ms2 := reconcileChangesOnMain cfg s.dag ms1
    { s with machines := updMachine s.machines m ms2 }

end Multi
