import AigitFormal.Multi.SyncTrunk

/-!
# Multi-machine protocol (`docs/multi/`): version sync, closing, re-enqueue, faults, and `step` (Round 2)

Completes the protocol transition system on top of `SyncTrunk.lean`:
* Steps 5a–5c (`doSyncReceiveVersions`, `doSyncCloseRemote`, `doSyncReenqueueReverted`).
* Adversary faults and identity actions (`killSync`, `setOnline`, `setPreLandBlock`, `resetRemote`,
  `forcePushRemote`, `remoteDirectCommit`, `forgetMachine`, `reinstallMachine`,
  `deliverStaleSheet`, `loseSelfSeq`, `dupSitePush`).
* Top-level `step`, `run`, `syncRound`, `Act.isNormal`, `Act.noForcePush`, and `Reach`.
-/

namespace Multi

/-! ## Steps 5a–5c: Receive versions, close remote changes, re-enqueue sync-reverted versions -/

/-- Record one version commit from another machine into `m`'s center if its base is in `m.main`.
Matches real `publish` (Rule 4 / F-09): ALWAYS rejects already-closed changes (no `fromLanding`
bypass!). When `fromLanding = true`, preserves `e.latest` on an open change while adding `ver` to
`knownVersions` and promoting any pending landing on `m.main`. -/
def receiveOneVersion (cfg : Cfg) (d : Dag) (m : MachineId) (ms : MachineState)
    (ver : CommitId) (fromLanding : Bool) : MachineState :=
  match commitVersionInfo d ver with
  | none => ms
  | some (ch, verSeq, owner, base) =>
    if owner == m || !isAncestor d base ms.main then ms
    else
      match findChange ms.changes ch with
      | some e =>
        if e.closed.isSome then ms
        else if fromLanding then
          if ms.knownVersions.contains ver then ms
          else
            reconcileChangesOnMain cfg d
              { ms with knownVersions := appendUnique ms.knownVersions ver }
        else
          if ms.knownVersions.contains ver && e.latest == ver then ms
          else
            let e' := { e with latest := ver, nextVerSeq := max e.nextVerSeq verSeq }
            reconcileChangesOnMain cfg d
              { ms with changes := upsertChange ms.changes e'
                        knownVersions := appendUnique ms.knownVersions ver }
      | none =>
        let e : ChangeEntry := { id := ch, owner := owner, closed := none, latest := ver, nextVerSeq := verSeq }
        reconcileChangesOnMain cfg d
          { ms with changes := upsertChange ms.changes e
                    knownVersions := appendUnique ms.knownVersions ver }

/-- Helper: receive versions listed in `sheet.landed` while their change is open
(or absent when `allowNew = true`). -/
def receiveLandedFromSheet (cfg : Cfg) (d : Dag) (m : MachineId) (ms : MachineState)
    (sheet : StatusSheet) (allowNew : Bool) : MachineState :=
  sheet.landed.foldl (fun acc le =>
    if le.ver < d.length && !acc.knownVersions.contains le.ver then
      let okOpen :=
        match findChange acc.changes le.change with
        | some e => e.closed.isNone
        | none   => allowNew
      if okOpen then receiveOneVersion cfg d m acc le.ver true else acc
    else acc) ms

/-- Step 5a (Receive versions): record other machines' versions listed in persistent
`acceptedSheets` (`changes` and `landed`), plus recover late landed versions from
`remote.versionRefs` (when online). -/
def doSyncReceiveVersions (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if ms.forgotten || ms.dupMachine then s
  else
    let ms1 := ms.acceptedSheets.foldl (fun acc (other, rs) =>
      if other == m then acc
      else
        match rs with
        | .forgotten _ => acc
        | .active sheet =>
          let accA := sheet.changes.foldl (fun acc2 (_, ver) =>
            if ver < s.dag.length then receiveOneVersion cfg s.dag m acc2 ver false
            else acc2) acc
          receiveLandedFromSheet cfg s.dag m accA sheet true) ms
    let ms2 :=
      if ms1.online then
        s.remote.versionRefs.foldl (fun acc vr =>
          if vr.owner == m then acc
          else if !(landingCommitsFor s.dag acc.main vr.change vr.ver).isEmpty then
            receiveOneVersion cfg s.dag m acc vr.ver true
          else acc) ms1
      else ms1
    { s with machines := updMachine s.machines m ms2 }

/-- Close decision for a single remote change entry in `doSyncCloseRemote` (Rule 6). -/
def closeOneChange (cfg : Cfg) (s : State) (m : MachineId) (ms : MachineState)
    (e : ChangeEntry) : ChangeEntry :=
  if e.owner == m || e.closed.isSome then e
  else if cfg.closeByVersionRef then
    if s.remote.versionRefs.any (fun vr => vr.ver == e.latest) then e
    else { e with closed := some .closed }
  else
    match findRemoteSheet ms.seenSheets e.owner with
    | none => e
    | some _ =>
      match findRemoteSheet ms.acceptedSheets e.owner with
      | none => e
      | some (.forgotten _) => { e with closed := some .closed }
      | some (.active sheet) =>
        if sheet.changes.any (fun p => p.1 == e.id) then e
        else
          let closeAbsent : ChangeEntry :=
            if cfg.closeWithoutSharedCheck then
              let hadAny := (computeLandings cfg.naiveDoubleLandRevert s.dag ms.main ms.knownVersions).any
                (fun r => r.change == e.id)
              { e with closed := some (if hadAny then .landed else .closed) }
            else
              let caughtUpToSheet := isAncestor s.dag sheet.syncedShared ms.main
              let caughtUpToShared := match ms.sync.lastShared with
                | some sh => isAncestor s.dag sh ms.main
                | none    => false
              let hasUnseenRevert := (revertsOfChange s.dag ms.main e.id).any
                (fun r => !isAncestor s.dag r sheet.syncedShared)
              if !caughtUpToSheet || !caughtUpToShared || hasUnseenRevert then e
              else
                let hasLive :=
                  if cfg.literalCloseOnlyKnown then
                    changeHasLiveLanding cfg.naiveDoubleLandRevert s.dag ms.main ms.knownVersions e.id
                  else
                    changeHasAnyTrunkLiveLanding cfg.naiveDoubleLandRevert s.dag ms.main e.id
                { e with closed := some (if hasLive then .landed else .closed) }
          let landedForCh := sheet.landed.filter (fun le => le.change == e.id)
          if landedForCh.isEmpty then
            closeAbsent
          else if cfg.neverCloseOnLanding then
            e
          else if cfg.literalCloseAnyLandedEntry then
            if landedForCh.any (fun le =>
                isCommitLive s.dag ms.main le.landCommit &&
                ms.knownVersions.contains le.ver &&
                liveVersion cfg.naiveDoubleLandRevert s.dag ms.main e.id le.ver) then
              { e with closed := some .landed }
            else e
          else
            if !landedForCh.all (fun le => isAncestor s.dag le.landCommit ms.main) then
              e
            else if landedForCh.any (fun le =>
                isCommitLive s.dag ms.main le.landCommit &&
                ms.knownVersions.contains le.ver &&
                liveVersion cfg.naiveDoubleLandRevert s.dag ms.main e.id le.ver) then
              { e with closed := some .landed }
            else if landedForCh.any (fun le =>
                isCommitLive s.dag ms.main le.landCommit && !ms.knownVersions.contains le.ver) then
              e
            else if cfg.literalCloseStayOnRevertedLanded then
              e
            else
              closeAbsent

/-- Step 5b (Close remote changes): first receives any missing versions listed in peers'
`landed` (while open, Rule 6 bullet 1), then applies `closeOneChange` to every change. -/
def doSyncCloseRemote (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if ms.forgotten || ms.dupMachine then s
  else
    let ms1 :=
      if ms.online then
        ms.acceptedSheets.foldl (fun acc (other, rs) =>
          if other == m || (findRemoteSheet acc.seenSheets other).isNone then acc
          else
            match rs with
            | .forgotten _ => acc
            | .active sheet => receiveLandedFromSheet cfg s.dag m acc sheet false) ms
      else ms
    let changes' := ms1.changes.map (closeOneChange cfg s m ms1)
    { s with machines := updMachine s.machines m { ms1 with changes := changes' } }

/-- Step 5c (Re-enqueue reverted versions, Rule 2): only when `ms.main` already includes
`ms.sync.lastShared` (unless `reenqueueWithoutMainCatchup`), re-enqueue each own sync-reverted
version (sorted by original landing order) if not live and not already requested since entry. -/
def doSyncReenqueueReverted (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if ms.forgotten || ms.dupMachine || cfg.skipReenqueue then s
  else
    let reqShared := !cfg.reenqueueBeforeShared
    let reqCaughtUp := !cfg.reenqueueBeforeShared && !cfg.reenqueueWithoutMainCatchup
    let revs := pendingSyncReverts cfg.ignoreSyncOwner reqShared reqCaughtUp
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

/-! ## Fault actions, identity actions, and full deterministic `step` -/

def doKillSync (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  { s with machines := updMachine s.machines m { ms with sync := SyncTmp.empty } }

def doSetOnline (s : State) (m : MachineId) (online : Bool) : State :=
  let ms := s.machines m
  { s with machines := updMachine s.machines m { ms with online := online } }

def doSetPreLandBlock (s : State) (m : MachineId) (blocked : Bool) : State :=
  let ms := s.machines m
  { s with machines := updMachine s.machines m { ms with preLandBlocksRollback := blocked } }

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

/-- Forget `target`: writes `.forgotten (oldSeq + 1)` (F-04: forgotten carries monotonic `seq`)
and deletes `target`'s version refs on remote. -/
def doForgetMachine (s : State) (target : MachineId) : State :=
  let oldSeq := match findRemoteSheet s.remote.sheets target with
    | some rs => rs.seq
    | none    => 0
  let sheets' := upsertRemoteSheet s.remote.sheets target (.forgotten (oldSeq + 1))
  let vrefs' := s.remote.versionRefs.filter fun vr => vr.owner != target
  { s with remote := { s.remote with sheets := sheets', versionRefs := vrefs' } }

/-- Re-run `install` on a forgotten machine `m` (`remote.md:101`): clears `forgotten`, writes an
active sheet with strictly larger `seq`, and restores `selfSheetCopy`/`selfSheetSeen` (F-04). -/
def doReinstallMachine (cfg : Cfg) (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  if !ms.online || ms.dupMachine then s
  else
    let remSeq := match findRemoteSheet s.remote.sheets m with
      | some rs => rs.seq
      | none    => 0
    let newSeq := max ms.sheetSeq remSeq + 1
    let sheet := buildStatusSheetAt cfg s.dag m ms newSeq
    let sheets' := upsertRemoteSheet s.remote.sheets m (.active sheet)
    let vrefs' := rebuildMachineVersionRefs m sheet s.remote.versionRefs
    let ms' := { ms with
      forgotten     := false
      sheetSeq      := newSeq
      selfSheetCopy := some (.active sheet)
      selfSheetSeen := some (.active sheet) }
    { s with
      remote   := { s.remote with sheets := sheets', versionRefs := vrefs' }
      machines := updMachine s.machines m ms' }

/-- Deliver an arbitrary (possibly stale) `.active` or `.forgotten` sheet from a second source
into `m`'s persistent `acceptedSheets` (F-04 & F-21). -/
def doDeliverStaleSheet (cfg : Cfg) (s : State) (m other : MachineId) (rs : RemoteSheet) :
    State :=
  let ms := s.machines m
  if other == m || ms.forgotten || ms.dupMachine then s
  else
    let accepted' := acceptRemoteSheet cfg ms.acceptedSheets other rs
    let ms' := { ms with acceptedSheets := accepted' }
    { s with machines := updMachine s.machines m ms' }

/-- Simulate losing machine `m`'s local self-sheet copy / `seq` counter (F-06). -/
def doLoseSelfSeq (s : State) (m : MachineId) : State :=
  let ms := s.machines m
  let ms' := { ms with sheetSeq := 0, selfSheetCopy := none, selfSheetSeen := none }
  { s with machines := updMachine s.machines m ms' }

/-- Simulate a second clone at `otherSite` sharing machine id `target` attempting to push its
status sheet with CAS `expected` (F-06). Under `{}` (`ignoreSiteAndCas = false`), it refuses to
overwrite a different `site`, refuses `.forgotten`, and requires CAS match `cur == expected`. -/
def doDupSitePush (cfg : Cfg) (s : State) (target : MachineId) (otherSite : SiteId)
    (changes : List (ChangeId × CommitId)) (expected : Option RemoteSheet) : State :=
  let cur := findRemoteSheet s.remote.sheets target
  let curSeq := match cur with | some rs => rs.seq | none => 0
  let siteOk :=
    if cfg.ignoreSiteAndCas then true
    else
      match cur with
      | none                => true
      | some (.active sh)   => sh.site == otherSite
      | some (.forgotten _) => false
  let casOk := cfg.ignoreSiteAndCas || (cur == expected)
  if !siteOk || !casOk then s
  else
    let syncedSh := match s.remote.shared with | some sh => sh | none => 0
    let sheet : StatusSheet := {
      seq := curSeq + 1
      site := otherSite
      syncedShared := syncedSh
      main := syncedSh
      changes := changes
      landed := []
    }
    let sheets' := upsertRemoteSheet s.remote.sheets target (.active sheet)
    { s with remote := { s.remote with sheets := sheets' } }

/-- Single deterministic transition step of the multi-machine protocol. -/
def step (cfg : Cfg) (s : State) : Act → State
  | .localPublish m ch base edits         => doLocalPublish cfg s m ch base edits
  | .localClose m ch reason               => doLocalClose cfg s m ch reason
  | .localLand m ver                      => kernelLandVersion cfg s m ver
  | .localRevert m landCommit             =>
    match kernelRevertLanding cfg s m landCommit none with
    | .ok s' => s'
    | _      => s
  | .localRollback m target               =>
    match kernelRollback cfg s m target none with
    | .ok s' => s'
    | _      => s
  | .localGitCommit m tag edits           => doLocalGitCommit cfg s m tag edits
  | .syncAsk m                            => doSyncAsk cfg s m
  | .syncPull m                           => doSyncPull cfg s m
  | .syncComputeMerge m                   => doSyncComputeMerge cfg s m
  | .syncPush m lostAnswer                => doSyncPush cfg s m lostAnswer
  | .syncAdvanceLocal m                   => doSyncAdvanceLocal cfg s m
  | .syncReceiveVersions m                => doSyncReceiveVersions cfg s m
  | .syncCloseRemote m                    => doSyncCloseRemote cfg s m
  | .syncReenqueueReverted m              => doSyncReenqueueReverted cfg s m
  | .killSync m                           => doKillSync s m
  | .setOnline m online                   => doSetOnline s m online
  | .setPreLandBlock m blocked            => doSetPreLandBlock s m blocked
  | .resetRemote                          => doResetRemote s
  | .forcePushRemote target               => doForcePushRemote s target
  | .remoteDirectCommit p tag edits frg   => doRemoteDirectCommit s p tag edits frg
  | .forgetMachine target                 => doForgetMachine s target
  | .reinstallMachine m                   => doReinstallMachine cfg s m
  | .deliverStaleSheet m other rs         => doDeliverStaleSheet cfg s m other rs
  | .loseSelfSeq m                        => doLoseSelfSeq s m
  | .dupSitePush t site chs exp           => doDupSitePush cfg s t site chs exp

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

/-- Standard safety-preserving predicate on actions: no remote replacement/force-push, no
forged landing/revert trailers pushed directly onto remote, and no duplicate-machine collision. -/
def Act.isNormal : Act → Bool
  | .resetRemote                       => false
  | .forcePushRemote _                 => false
  | .remoteDirectCommit _ _ _ (some _) => false
  | .dupSitePush _ _ _ _               => false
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
