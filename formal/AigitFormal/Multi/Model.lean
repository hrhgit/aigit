import AigitFormal.Multi.Kernel

/-!
# Multi-machine protocol (`docs/multi/`): sync steps, faults, and transition relation

Implements each sync micro-step (`syncAsk`, `syncPull`, `syncComputeMerge` with single-step
`抢输` lost-race revert, `syncPush` with optional lost answer, `syncAdvanceLocal`,
`syncReceiveVersions`, `syncCloseRemote`, `syncReenqueueReverted`), adversary faults
(`killSync`, `setOnline`, `resetRemote`, `forcePushRemote`, `remoteDirectCommit`,
`forgetMachine`, `deliverStaleSheet`), and the top-level `step` / `run` / `syncRound` / `Reach`.
-/

namespace Multi

/-! ## Sync program micro-steps -/

/-- Accept a remote status sheet for `other` into `pulledSheets`, honoring `seq` monotonicity
unless `cfg.ignoreSheetSeq` is enabled. -/
def acceptRemoteSheet (cfg : Cfg) (pulled : List (MachineId × RemoteSheet))
    (other : MachineId) (rs : RemoteSheet) : List (MachineId × RemoteSheet) :=
  match rs with
  | .forgotten => upsertRemoteSheet pulled other .forgotten
  | .active sh =>
    if cfg.ignoreSheetSeq then
      upsertRemoteSheet pulled other (.active sh)
    else
      match findRemoteSheet pulled other with
      | none => upsertRemoteSheet pulled other (.active sh)
      | some .forgotten => pulled
      | some (.active oldSh) =>
        if oldSh.seq < sh.seq then upsertRemoteSheet pulled other (.active sh)
        else pulled

/-- Step 1 (Ask): check remote reachability and whether this machine has been forgotten. -/
def doSyncAsk (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if !ms.online || ms.forgotten then s
  else if findRemoteSheet s.remote.sheets m == some .forgotten then
    { s with machines := updMachine s.machines m { ms with forgotten := true } }
  else s

/-- Step 2 (Pull): pull `remote.shared` into `sync.lastShared` and pull others' status sheets
into `sync.pulledSheets` (respecting `seq` monotonicity). -/
def doSyncPull (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if !ms.online || ms.forgotten then s
  else if findRemoteSheet s.remote.sheets m == some .forgotten then
    { s with machines := updMachine s.machines m { ms with forgotten := true } }
  else
    let pulled' := s.remote.sheets.foldl (fun acc (other, rs) =>
      if other == m then acc else acceptRemoteSheet cfg acc other rs) ms.sync.pulledSheets
    let sharedChanged := ms.sync.lastShared != s.remote.shared
    let sync' : SyncTmp := {
      lastShared   := s.remote.shared
      pulledSheets := pulled'
      pendingMerge := if sharedChanged then none else ms.sync.pendingMerge
      mainConflict := if sharedChanged then false else ms.sync.mainConflict
    }
    { s with machines := updMachine s.machines m { ms with sync := sync' } }

/-- Follow "撤不动就先撤后面那个" (`docs/multi/trunk.md` step 2) starting at conflicting landing
`target` among local-only live landings `locals` (sorted oldest first). Performs at most ONE
revert commit so crashes can interleave between any two reverts. -/
def revertWithBlockers (cfg : Cfg) (s : State) (m : MachineId) (locals : List CommitId) :
    Nat → CommitId → State
  | 0, _ =>
    let ms := s.machines m
    let ms' := { ms with sync := { ms.sync with mainConflict := true, pendingMerge := none } }
    { s with machines := updMachine s.machines m ms' }
  | fuel + 1, target =>
    match kernelRevertLanding cfg s m target (some m) with
    | (s', none) =>
      let ms' := s'.machines m
      let ms'' := { ms' with sync := { ms'.sync with pendingMerge := none, mainConflict := false } }
      { s' with machines := updMachine s'.machines m ms'' }
    | (_, some blockFiles) =>
      let laterBlockers := locals.filter fun c =>
        decide (target < c) && listsIntersect (commitChangedFiles s.dag c) blockFiles
      match laterBlockers.getLast? with
      | some nextTarget => revertWithBlockers cfg s m locals fuel nextTarget
      | none =>
        let ms := s.machines m
        let ms' := { ms with sync := { ms.sync with mainConflict := true, pendingMerge := none } }
        { s with machines := updMachine s.machines m ms' }

/-- Step 3 (Trunk / Merge / `抢输`): compare `m.main` with `sync.lastShared`. If diverged and
clean, build merge commit (`p1 = shared`, `p2 = local`) without moving `m.main` yet (unless
`cfg.advanceBeforePush`); if conflicted, execute ONE lost-race revert step. -/
def doSyncComputeMerge (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if ms.forgotten then s
  else
    match ms.sync.lastShared with
    | none =>
      let ms' := { ms with sync := { ms.sync with pendingMerge := some ms.main, mainConflict := false } }
      { s with machines := updMachine s.machines m ms' }
    | some sh =>
      if ms.main == sh then
        let ms' := { ms with sync := { ms.sync with pendingMerge := none, mainConflict := false } }
        { s with machines := updMachine s.machines m ms' }
      else if isAncestor s.dag sh ms.main then
        let ms' := { ms with sync := { ms.sync with pendingMerge := some ms.main, mainConflict := false } }
        { s with machines := updMachine s.machines m ms' }
      else if isAncestor s.dag ms.main sh then
        if cfg.keepOwnFirstParent && !(firstParentChain s.dag sh).contains ms.main then
          let node : CommitNode := {
            parents := [ms.main, sh]
            kind    := .merge m
            tree    := treeOf s.dag sh
          }
          let (dag', mc) := internCommit s.dag node
          let ms' := { ms with sync := { ms.sync with pendingMerge := some mc, mainConflict := false } }
          { s with dag := dag', machines := updMachine s.machines m ms' }
        else
          let ms' := { ms with sync := { ms.sync with pendingMerge := none, mainConflict := false } }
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
              sync := { ms.sync with pendingMerge := some mc, mainConflict := false } }
            let ms2 := reconcileChangesOnMain cfg dag' m ms1
            { s with dag := dag', machines := updMachine s.machines m ms2 }
          else
            let ms' := { ms with sync := { ms.sync with pendingMerge := some mc, mainConflict := false } }
            { s with dag := dag', machines := updMachine s.machines m ms' }
        | .conflict cfiles =>
          let locals := localOnlyLiveLandings s.dag sh ms.main ms.knownVersions
          let hitting := locals.filter fun c => listsIntersect (commitChangedFiles s.dag c) cfiles
          match hitting.getLast? with
          | some latestHit => revertWithBlockers cfg s m locals (locals.length + 1) latestHit
          | none =>
            let ms' := { ms with sync := { ms.sync with mainConflict := true, pendingMerge := none } }
            { s with machines := updMachine s.machines m ms' }

/-- Build machine `m`'s status sheet before executing `git push` (`docs/multi/remote.md`,
plus Question 4 fix: always carries `syncedShared` and keeps `landing` until confirmed). -/
def buildStatusSheet (cfg : Cfg) (d : Dag) (m : MachineId) (ms : MachineState) : StatusSheet :=
  let syncedSh := match ms.sync.lastShared with
    | some sh => mergeBase d ms.main sh
    | none    => 0
  let entries := ms.changes.filterMap fun e =>
    if e.owner != m then none
    else
      match e.closed with
      | none => some (e.id, SheetEntry.latest e.latest)
      | some .landed =>
        if cfg.optimisticOmitLanding then none
        else
          match latestLiveLandingOfChange cfg.naiveDoubleLandRevert d ms.main ms.knownVersions e.id with
          | some landC =>
            if !isAncestor d landC syncedSh then some (e.id, SheetEntry.landing landC)
            else none
          | none => none
      | some .closed => none
  { seq := ms.sheetSeq + 1, syncedShared := syncedSh, main := ms.main, entries := entries }

/-- Rebuild machine `m`'s version refs on the remote: latest version of each open change of `m`,
plus any landed version of `m` (pruning superseded unlanded versions). -/
def rebuildMachineVersionRefs (d : Dag) (m : MachineId) (ms : MachineState)
    (existing : List VersionRef) : List VersionRef :=
  let others := existing.filter fun vr => vr.owner != m
  let openRefs := ms.changes.filterMap fun e =>
    if e.owner == m && e.closed.isNone then some { owner := m, change := e.id, ver := e.latest }
    else none
  let landedRefs := ms.knownVersions.filterMap fun v =>
    match commitVersionInfo d v with
    | some (ch, _, owner, _) =>
      if owner == m && !(landingCommitsFor d ms.main v).isEmpty then
        some { owner := m, change := ch, ver := v }
      else none
    | none => none
  (openRefs ++ landedRefs).foldl appendUnique others

/-- Step 4 (Push): push trunk (accepted iff fast-forward on `remote.shared`), status sheet,
and version refs (deleting superseded unlanded refs). Non-atomic: even when trunk push is
rejected, status sheet and version refs still go through (`docs/multi/remote.md`). When
`lostAnswer = true`, remote updates succeed but `sync.lastShared` does not record the reply. -/
def doSyncPush (cfg : Cfg) (s : State) (m : MachineId) (lostAnswer : Bool) : State :=
  let ms := s.machines m
  if !ms.online || ms.forgotten then s
  else if findRemoteSheet s.remote.sheets m == some .forgotten then
    { s with machines := updMachine s.machines m { ms with forgotten := true } }
  else
    let pushTarget? : Option CommitId :=
      match ms.sync.pendingMerge with
      | some mc => some mc
      | none =>
        match ms.sync.lastShared with
        | none => some ms.main
        | some sh =>
          if isAncestor s.dag sh ms.main && ms.main != sh then some ms.main
          else none
    let (shared', lastShared') :=
      match pushTarget? with
      | none => (s.remote.shared, ms.sync.lastShared)
      | some t =>
        let ok := match s.remote.shared with
          | none     => true
          | some cur => isAncestor s.dag cur t
        if ok then
          (some t, if lostAnswer then none else some t)
        else
          (s.remote.shared, ms.sync.lastShared)
    let sheet := buildStatusSheet cfg s.dag m ms
    let sheets' := upsertRemoteSheet s.remote.sheets m (.active sheet)
    let vrefs' := rebuildMachineVersionRefs s.dag m ms s.remote.versionRefs
    let ms' := { ms with
      sheetSeq := sheet.seq
      sync     := { ms.sync with lastShared := lastShared', pendingMerge := none } }
    let remote' : RemoteState := {
      shared      := shared'
      sheets      := sheets'
      versionRefs := vrefs'
    }
    { s with remote := remote', machines := updMachine s.machines m ms' }

/-- Step 4b (Advance local trunk): move `m.main` to `sync.lastShared` when `m.main` is an
ancestor of `sync.lastShared` (shared trunk). Never moves `m.main` to an unconfirmed commit. -/
def doSyncAdvanceLocal (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if ms.forgotten then s
  else
    match ms.sync.lastShared with
    | none => s
    | some sh =>
      if cfg.keepOwnFirstParent && !(firstParentChain s.dag sh).contains ms.main then s
      else kernelAdvanceShared cfg s m sh

/-- Record one version commit from another machine into `m`'s center if its base is already in
`m.main`'s history. When `fromLanding = false` (from owner's status sheet), updates `e.latest`
on open changes and refuses closed changes; when `fromLanding = true` (recovering a landed
version from `remote.versionRefs`), adds to `knownVersions` without overwriting `e.latest`. -/
def receiveOneVersion (cfg : Cfg) (d : Dag) (m : MachineId) (ms : MachineState)
    (ver : CommitId) (fromLanding : Bool) : MachineState :=
  match commitVersionInfo d ver with
  | none => ms
  | some (ch, verSeq, owner, base) =>
    if owner == m || !isAncestor d base ms.main then ms
    else
      match findChange ms.changes ch with
      | some e =>
        if fromLanding then
          if ms.knownVersions.contains ver then ms
          else
            reconcileChangesOnMain cfg d m
              { ms with knownVersions := appendUnique ms.knownVersions ver }
        else
          if e.closed.isSome then ms
          else if ms.knownVersions.contains ver && e.latest == ver then ms
          else
            let e' := { e with latest := ver, nextVerSeq := max e.nextVerSeq verSeq }
            reconcileChangesOnMain cfg d m
              { ms with changes := upsertChange ms.changes e'
                        knownVersions := appendUnique ms.knownVersions ver }
      | none =>
        let e : ChangeEntry := { id := ch, owner := owner, closed := none, latest := ver, nextVerSeq := verSeq }
        reconcileChangesOnMain cfg d m
          { ms with changes := upsertChange ms.changes e
                    knownVersions := appendUnique ms.knownVersions ver }

/-- Step 5a (Receive versions): record other machines' versions listed in `pulledSheets` (when
their base is in `m.main`), plus recover landed versions whose landing commit arrived first. -/
def doSyncReceiveVersions (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if ms.forgotten then s
  else
    let ms1 := ms.sync.pulledSheets.foldl (fun acc (other, rs) =>
      if other == m then acc
      else
        match rs with
        | .forgotten => acc
        | .active sheet =>
          sheet.entries.foldl (fun acc2 (_, se) =>
            match se with
            | .latest ver =>
              if ver < s.dag.length then
                receiveOneVersion cfg s.dag m acc2 ver false
              else acc2
            | .landing _ => acc2) acc) ms
    let ms2 := s.remote.versionRefs.foldl (fun acc vr =>
      if vr.owner == m then acc
      else if !(landingCommitsFor s.dag acc.main vr.ver).isEmpty then
        receiveOneVersion cfg s.dag m acc vr.ver true
      else acc) ms1
    { s with machines := updMachine s.machines m ms2 }

/-- Close decision for a single remote change entry in `doSyncCloseRemote`. -/
def closeOneChange (cfg : Cfg) (s : State) (m : MachineId) (ms : MachineState)
    (e : ChangeEntry) : ChangeEntry :=
  if e.owner == m || e.closed.isSome then e
  else if cfg.closeByVersionRef then
    if s.remote.versionRefs.any (fun vr => vr.ver == e.latest) then e
    else { e with closed := some .closed }
  else
    match findRemoteSheet ms.sync.pulledSheets e.owner with
    | none => e
    | some .forgotten => { e with closed := some .closed }
    | some (.active sheet) =>
      match sheet.entries.find? (fun p => p.1 == e.id) with
      | some (_, .latest _) => e
      | some (_, .landing landC) =>
        if cfg.neverCloseOnLanding then e
        else if isCommitLive s.dag ms.main landC &&
                changeHasLiveLanding cfg.naiveDoubleLandRevert s.dag ms.main ms.knownVersions e.id then
          { e with closed := some .landed }
        else e
      | none =>
        if cfg.closeWithoutSharedCheck then
          let hadAny := (computeLandings cfg.naiveDoubleLandRevert s.dag ms.main ms.knownVersions).any
            (fun r => r.change == e.id)
          { e with closed := some (if hadAny then .landed else .closed) }
        else
          let caughtUpToSheet := isAncestor s.dag sheet.syncedShared ms.main
          let caughtUpToShared := match ms.sync.lastShared with
            | some sh => isAncestor s.dag sh ms.main
            | none    => true
          if !caughtUpToSheet || !caughtUpToShared then e
          else if changeHasLiveLanding cfg.naiveDoubleLandRevert s.dag ms.main ms.knownVersions e.id then
            { e with closed := some .landed }
          else if (revertsOfChange s.dag ms.main e.id).any
              (fun r => !isAncestor s.dag r sheet.syncedShared) then
            e
          else
            { e with closed := some .closed }

/-- Step 5b (Close remote changes): close open changes owned by other machines according to their
status sheet (`docs/multi/versions.md`, with Question 4 fixes). -/
def doSyncCloseRemote (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if ms.forgotten then s
  else
    let changes' := ms.changes.map (closeOneChange cfg s m ms)
    { s with machines := updMachine s.machines m { ms with changes := changes' } }

/-- Step 5c (Re-enqueue reverted versions): for each own sync-marked revert already in shared
trunk (sorted by original landing order), re-enqueue its version if not already requested after
that revert entered shared trunk (`docs/multi/trunk.md` step 5, with Question 3 fixes). -/
def doSyncReenqueueReverted (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if ms.forgotten || cfg.skipReenqueue then s
  else
    let revs := pendingSyncReverts cfg.ignoreSyncOwner (!cfg.reenqueueBeforeShared)
      s.dag ms.sync.lastShared ms.main m
    revs.foldl (fun acc (_, targetL, ver, entryC) =>
      let mcur := acc.machines m
      let alreadyLive := match commitLanding acc.dag targetL with
        | some (ch, _) => liveVersion cfg.naiveDoubleLandRevert acc.dag mcur.main ch ver
        | none         => false
      let alreadyAsked :=
        if cfg.dedupOnlySameMain then false
        else mcur.reqLog.any (fun r => r.ver == ver && isAncestor acc.dag entryC r.mainAt)
      if alreadyLive || alreadyAsked then acc
      else kernelLandVersion cfg acc m ver) s

/-! ## Fault actions and full deterministic `step` -/

def doKillSync (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  { s with machines := updMachine s.machines m { ms with sync := SyncTmp.empty } }

def doSetOnline (s : State) (m : MachineId) (online : Bool) : State :=
  let ms := s.machines m
  { s with machines := updMachine s.machines m { ms with online := online } }

def doResetRemote (s : State) : State :=
  { s with remote := { shared := none, sheets := [], versionRefs := [] } }

def doForcePushRemote (s : State) (target : CommitId) : State :=
  if target < s.dag.length then
    { s with remote := { s.remote with shared := some target } }
  else s

def remoteDirectOk (s : State) (parent : CommitId) (forged : Option ForgedTrailer) : Bool :=
  let parentOk := match s.remote.shared with
    | none     => true
    | some cur => parent == cur
  let forgedOk := match forged with
    | some (.revert t) => t < s.dag.length
    | _                => true
  parent < s.dag.length && parentOk && forgedOk

def doRemoteDirectCommit (s : State) (parent : CommitId) (tag : Nat)
    (edits : List (FileId × Val)) (forged : Option ForgedTrailer) : State :=
  if remoteDirectOk s parent forged then
    let newTree := applyEdits (treeOf s.dag parent) edits
    let node : CommitNode := { parents := [parent], kind := .git 999 tag forged, tree := newTree }
    let (dag', cid) := internCommit s.dag node
    { s with dag := dag', remote := { s.remote with shared := some cid } }
  else s

def doForgetMachine (s : State) (target : MachineId) : State :=
  let sheets' := upsertRemoteSheet s.remote.sheets target .forgotten
  let vrefs' := s.remote.versionRefs.filter fun vr => vr.owner != target
  { s with remote := { s.remote with sheets := sheets', versionRefs := vrefs' } }

def doDeliverStaleSheet (cfg : Cfg) (s : State) (m other : MachineId) (sheet : StatusSheet) :
    State :=
  let ms := s.machines m
  if other == m || ms.forgotten then s
  else
    let pulled' := acceptRemoteSheet cfg ms.sync.pulledSheets other (.active sheet)
    let ms' := { ms with sync := { ms.sync with pulledSheets := pulled' } }
    { s with machines := updMachine s.machines m ms' }

/-- Single deterministic transition step of the multi-machine protocol. -/
def step (cfg : Cfg) (s : State) : Act → State
  | .localPublish m ch base edits         => doLocalPublish cfg s m ch base edits
  | .localClose m ch                      => doLocalClose s m ch
  | .localLand m ver                      => kernelLandVersion cfg s m ver
  | .localRevert m landCommit             => (kernelRevertLanding cfg s m landCommit none).1
  | .localGitCommit m tag edits           => doLocalGitCommit cfg s m tag edits
  | .syncAsk m                            => doSyncAsk s m
  | .syncPull m                           => doSyncPull cfg s m
  | .syncComputeMerge m                   => doSyncComputeMerge cfg s m
  | .syncPush m lostAnswer                => doSyncPush cfg s m lostAnswer
  | .syncAdvanceLocal m                   => doSyncAdvanceLocal cfg s m
  | .syncReceiveVersions m                => doSyncReceiveVersions cfg s m
  | .syncCloseRemote m                    => doSyncCloseRemote cfg s m
  | .syncReenqueueReverted m              => doSyncReenqueueReverted cfg s m
  | .killSync m                           => doKillSync s m
  | .setOnline m online                   => doSetOnline s m online
  | .resetRemote                          => doResetRemote s
  | .forcePushRemote target               => doForcePushRemote s target
  | .remoteDirectCommit p tag edits frg   => doRemoteDirectCommit s p tag edits frg
  | .forgetMachine target                 => doForgetMachine s target
  | .deliverStaleSheet m other sheet      => doDeliverStaleSheet cfg s m other sheet

def run (cfg : Cfg) (s : State) (acts : List Act) : State :=
  acts.foldl (step cfg) s

/-- One full uninterrupted sync round for machine `m` (`docs/multi/README.md` steps 1–5). -/
def syncRound (m : MachineId) : List Act :=
  [ .syncAsk m
  , .syncPull m
  , .syncComputeMerge m
  , .syncPush m false
  , .syncAdvanceLocal m
  , .syncReceiveVersions m
  , .syncCloseRemote m
  , .syncReenqueueReverted m ]

/-- Standard safety-preserving predicate on actions: no remote replacement/force-push, and no
forged landing/revert trailers pushed directly onto remote. -/
def Act.isNormal : Act → Bool
  | .resetRemote                       => false
  | .forcePushRemote _                 => false
  | .remoteDirectCommit _ _ _ (some _) => false
  | _                                  => true

/-- Predicate allowing everything except remote reset / force-push (permits forged commits
for Question 2 analysis). -/
def Act.noForcePush : Act → Bool
  | .resetRemote       => false
  | .forcePushRemote _ => false
  | _                  => true

/-- Multi-step reachability under an arbitrary action filter `allowed`. -/
inductive Reach (cfg : Cfg) (allowed : Act → Prop) : State → Prop where
  | init : Reach cfg allowed initState
  | step {s : State} (a : Act) : allowed a → Reach cfg allowed s → Reach cfg allowed (step cfg s a)

theorem Reach.run {cfg : Cfg} {allowed : Act → Prop} {s : State} (hs : Reach cfg allowed s) :
    ∀ acts : List Act, (∀ a ∈ acts, allowed a) → Reach cfg allowed (run cfg s acts)
  | [], _ => hs
  | a :: rest, hall =>
    Reach.run (Reach.step a (hall a (List.Mem.head _)) hs) rest
      (fun x hx => hall x (List.Mem.tail _ hx))

end Multi
