import AigitFormal.Multi.History

/-!
# Multi-machine protocol: local center kernel operations

Models the local center's behavior including the three kernel extensions in
`docs/plugins/multi-machine.md`:
1. `kernelAdvanceShared`: `advance` with `shared = true` moves `m.main` directly to any
   descendant commit without creating a merge commit, accepting landing/revert trailers.
2. `reconcileChangesOnMain`: landing records (`cachedLandings`) are derived purely from trunk
   history (`computeLandings`) for versions present in `knownVersions`, closing owner changes
   that become live-landed and reopening `landed`-closed changes whose landing is no longer live.
3. `doLocalPublish`, `doLocalClose`, `kernelLandVersion`, `kernelRevertLanding`,
   `doLocalGitCommit`: local center operations (idempotent landing requests, revert with
   conflict reporting for `抢输`, plain git commits on `main`).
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

/-! ## Local center kernel operations -/

/-- Recompute `cachedLandings` from `ms.main` and `ms.knownVersions`, closing owner's open
changes that became live-landed and reopening `landed`-closed changes whose landing is no longer
live (e.g., after a revert). -/
def reconcileChangesOnMain (cfg : Cfg) (d : Dag) (m : MachineId) (ms : MachineState) :
    MachineState :=
  let landings := computeLandings cfg.naiveDoubleLandRevert d ms.main ms.knownVersions
  let changes' := ms.changes.map fun e =>
    let nowLive := landings.any fun r => r.change == e.id && r.live
    match e.closed with
    | none =>
      if e.owner == m && nowLive then { e with closed := some .landed } else e
    | some .landed =>
      if !nowLive then { e with closed := none } else e
    | some .closed => e
  { ms with cachedLandings := landings, changes := changes' }

/-- Publish a new version locally on machine `m` (opening a new change owned by `m`, or adding
a new version to an open change owned by `m`; `base` must be in `m.main`'s history). -/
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
      let ms' := reconcileChangesOnMain cfg dag' m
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
        let ms' := reconcileChangesOnMain cfg dag' m
          { ms with changes := upsertChange ms.changes e'
                    knownVersions := appendUnique ms.knownVersions verId }
        { s with dag := dag', machines := updMachine s.machines m ms' }

/-- Explicitly close an open change on machine `m` (reason `closed`). -/
def doLocalClose (s : State) (m : MachineId) (ch : ChangeId) : State :=
  let ms := s.machines m
  match findChange ms.changes ch with
  | some e =>
    if e.closed.isSome then s
    else
      let ms' := { ms with changes := upsertChange ms.changes { e with closed := some .closed } }
      { s with machines := updMachine s.machines m ms' }
  | none => s

/-- Simplified local landing request (`enqueue land ver`): merges cleanly → lands immediately;
conflicts → rejected and recorded in `reqLog`; duplicate at same `main` or already live-landed
is a no-op. Can land another machine's change if its version is in `ms.knownVersions`. -/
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
                let ms2 := reconcileChangesOnMain cfg dag' m ms1
                { s with dag := dag', machines := updMachine s.machines m ms2 }

/-- Revert a live landing commit `landCommit` on machine `m`. Returns `(state', none)` on clean
revert (or no-op if not live), or `(s, some conflictFiles)` if blocked by a later commit. -/
def kernelRevertLanding (cfg : Cfg) (s : State) (m : MachineId) (landCommit : CommitId)
    (syncBy : Option MachineId) : State × Option (List FileId) :=
  let ms := s.machines m
  match commitLanding s.dag landCommit, firstParent s.dag landCommit with
  | some (ch, ver), some lp =>
    if !ms.knownVersions.contains ver then (s, none)
    else if !isCommitLive s.dag ms.main landCommit then (s, none)
    else if syncBy.isNone && !liveVersion cfg.naiveDoubleLandRevert s.dag ms.main ch ver then (s, none)
    else
      match merge3Tree (treeOf s.dag landCommit) (treeOf s.dag lp) (treeOf s.dag ms.main) with
      | .conflict files => (s, some files)
      | .ok revertedTree =>
        let node : CommitNode := {
          parents := [ms.main]
          kind    := .revert landCommit syncBy
          tree    := revertedTree
        }
        let (dag', revId) := internCommit s.dag node
        let ms1 := { ms with main := revId }
        let ms2 := reconcileChangesOnMain cfg dag' m ms1
        ({ s with dag := dag', machines := updMachine s.machines m ms2 }, none)
  | _, _ => (s, none)

/-- Plain git commit on machine `m`'s `main` branch (`docs/multi/trunk.md`). -/
def doLocalGitCommit (cfg : Cfg) (s : State) (m : MachineId) (tag : Nat)
    (edits : List (FileId × Val)) : State :=
  let ms := s.machines m
  let newTree := applyEdits (treeOf s.dag ms.main) edits
  let node : CommitNode := { parents := [ms.main], kind := .git m tag none, tree := newTree }
  let (dag', gid) := internCommit s.dag node
  let ms1 := { ms with main := gid }
  let ms2 := reconcileChangesOnMain cfg dag' m ms1
  { s with dag := dag', machines := updMachine s.machines m ms2 }

/-- Kernel `advance` with `shared = true`: moves `m.main` directly to any descendant `target`
without creating a merge commit, recomputing landing records from trunk history. -/
def kernelAdvanceShared (cfg : Cfg) (s : State) (m : MachineId) (target : CommitId) : State :=
  let ms := s.machines m
  if ms.main == target || !isAncestor s.dag ms.main target then s
  else
    let ms1 := { ms with main := target }
    let ms2 := reconcileChangesOnMain cfg s.dag m ms1
    { s with machines := updMachine s.machines m ms2 }

end Multi
