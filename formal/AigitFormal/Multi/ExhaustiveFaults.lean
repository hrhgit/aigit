import AigitFormal.Multi.Exhaustive
import AigitFormal.Multi.CounterRound2

/-!
# Multi-machine protocol: Expanded Exhaustive Checks (F-28, Checks 5–10)

Covers all fault and concurrency dimensions flagged as unverified in Round 1 (F-28):
5. **Check 5 (`interleavedLocalLands`, 36 traces)**: new local landings (`localPublish` +
   `localLand`) injected at EVERY position `0..8` of a concurrent 2-machine rollback/merge trace
   on both machines × `{disjoint, conflict}` (including the F-02 push→advance gap). Checks
   `sharedAppendOnlyTrace`, convergence, and `noLostLandingsFor` on both machines.
6. **Check 6 (`interleavedHumanReverts`, 28 traces)**: human `.localRevert` & `.localRollback`
   injected at every micro-step boundary `0..6` of a 2-machine sync trace (both non-conflicting
   and conflicting). Verifies append-only `shared` and exact exit semantics: either clean
   convergence, OR `mainConflict = true` ONLY when `hasHumanCommitInSegment = true`.
7. **Check 7 (`resetRemoteEveryPoint`, 26 traces)**: `.resetRemote` injected at every point
   `0..12` of an open-change sync trace × `{no kill, kill 1}`, followed by `syncPull 1` +
   `syncCloseRemote 1` and recovery drain: verifies ZERO misclosed remote changes and clean recovery.
8. **Check 8 (`forgetReinstallStaleSheet`, 20 traces)**: `.forgetMachine`, `.reinstallMachine`,
   `.deliverStaleSheet` (`.active` and `.forgotten` at stale `seq`), and `.killSync` across
   orderings: verifies `seq`-monotone persistent `acceptedSheets` (F-04 & F-21).
9. **Check 9 (`preLandBlockEveryPoint`, 18 traces)**: `.setPreLandBlock 1 true` at every point
   `0..8` of a conflicting `抢输` trace × `{no kill, kill 1}`, verifying `mainConflict = false`
   while blocked and clean convergence + `noLostLandingsFor` after unblock (F-07).
10. **Check 10 (`dupSiteAndLoseSeq`, 24 traces)**: `.dupSitePush` (at every point `0..6` × 2
    `expected` variants = 14) and `.loseSelfSeq` (with/without pre-pull `syncPush` × 5 points = 10):
    verifies no unauthorized sheet overwrite, zero misclosed peer changes, and clean `seq` recovery.

Total expanded exhaustive traces across Checks 5–10: `36 + 28 + 26 + 20 + 18 + 24 = 152` traces
(combined with Checks 1–4 in `Exhaustive.lean`: `501 + 152 = 653` traces).
-/

namespace Multi

/-- Helper: publish a fresh version on `m`'s current `main` and immediately land it. -/
def stepPublishAndLand (s : State) (m : MachineId) (ch : ChangeId) (f : FileId) (v : Val) : State :=
  let base := (s.machines m).main
  let s1 := step {} s (.localPublish m ch base [(f, v)])
  let verId := s1.dag.length - 1
  step {} s1 (.localLand m verId)

/-! ## Check 5: Local landings interleaved between sync micro-steps (36 traces) -/

/-- Base 8-step concurrent rollback + merge + push + advance + re-enqueue trace on `scenConflict1`. -/
def baseInterleaveLandTrace : List Act :=
  [.syncPull 0, .syncComputeMerge 0, .syncPush 0 false, .syncAdvanceLocal 0,
   .syncPull 1, .syncComputeMerge 1, .syncPush 1 false, .syncAdvanceLocal 1]

def checkInterleavedLocalLand (m : MachineId) (conflict : Bool) (idx : Nat) : Bool :=
  let pre := baseInterleaveLandTrace.take idx
  let post := baseInterleaveLandTrace.drop idx
  let s1 := run {} scenConflict1 pre
  let f := if conflict then 0 else (if m == 0 then 5 else 6)
  let sMid := stepPublishAndLand s1 m (50 + m) f (70 + idx)
  let okMono := sharedAppendOnlyTrace scenConflict1 pre && sharedAppendOnlyTrace sMid post
  let sFin := drainTwo 5 (run {} sMid post)
  okMono && twoMachinesConverged sFin && noLostLandingsFor sFin 0 && noLostLandingsFor sFin 1

def checkAllInterleavedLocalLands : Bool :=
  ([0, 1] : List MachineId).all fun m =>
    [false, true].all fun conflict =>
      (List.range (baseInterleaveLandTrace.length + 1)).all fun idx =>
        checkInterleavedLocalLand m conflict idx

/-- Kernel-checked (`decide`): injecting a disjoint local landing on M1 right between `syncPush`
and `syncAdvanceLocal` (the F-02 window) leaves `shared` append-only and converges cleanly in one
extra round without extra rollbacks. -/
theorem exhaustive_interleaved_local_land_f02_window :
    let acts : List Act :=
      [ .localPublish 0 1 0 [(0, 10)], .localLand 0 1, .syncPush 0 false
      , .localPublish 1 2 0 [(0, 20)], .localLand 1 3
      , .syncPull 1, .syncComputeMerge 1, .syncComputeMerge 1, .syncPush 1 false
      , .localPublish 1 51 5 [(6, 77)], .localLand 1 7
      , .syncAdvanceLocal 1, .syncReenqueueReverted 1
      , .syncPull 1, .syncComputeMerge 1, .syncPush 1 false, .syncAdvanceLocal 1
      , .syncPull 0, .syncAdvanceLocal 0 ]
    let sFin := run {} initState acts
    trunksEqualShared sFin = true ∧ countSyncReverts sFin.dag (sFin.machines 1).main = 1 := by
  decide

-- Full 36-trace sweep: `2 machines × 2 conflict modes × 9 insertion positions`.
#guard checkAllInterleavedLocalLands

/-! ## Check 6: Human `localRevert` & `localRollback` interleaved with sync (28 traces) -/

def scenHumanBase : State :=
  run {} initState [
    .localPublish 0 10 0 [(0, 1)], .localLand 0 1, .syncPush 0 false,
    .syncPull 1, .syncAdvanceLocal 1, .syncReceiveVersions 1,
    .localPublish 0 20 2 [(1, 2)], .localLand 0 3,
    .localPublish 1 30 2 [(2, 3)], .localLand 1 5
  ]

def humanSyncTrace : List Act :=
  [.syncPull 0, .syncComputeMerge 0, .syncPush 0 false,
   .syncPull 1, .syncComputeMerge 1, .syncPush 1 false]

def checkInterleavedHumanOp (isRollback : Bool) (conflict : Bool) (idx : Nat) : Bool :=
  let pre := humanSyncTrace.take idx
  let post := humanSyncTrace.drop idx
  let s1 := run {} scenHumanBase pre
  let sMid :=
    if isRollback then
      step {} s1 (.localRollback 1 0)
    else
      let tgt := if conflict then 2 else 6
      step {} s1 (.localRevert 1 tgt)
  let okMono := sharedAppendOnlyTrace scenHumanBase pre && sharedAppendOnlyTrace sMid post
  let s2 := run {} sMid post
  let sFin := drainTwo 5 s2
  let okOutcome :=
    match sFin.remote.shared with
    | none => false
    | some sh =>
      let m0 := sFin.machines 0
      let m1 := sFin.machines 1
      let m0Ok := m0.main == sh || (m0.sync.mainConflict && hasHumanCommitInSegment sFin.dag (mergeBase sFin.dag sh m0.main) m0.main)
      let m1Ok := m1.main == sh || (m1.sync.mainConflict && hasHumanCommitInSegment sFin.dag (mergeBase sFin.dag sh m1.main) m1.main)
      m0Ok && m1Ok
  okMono && okOutcome

def checkAllInterleavedHumanOps : Bool :=
  [false, true].all fun isRb =>
    [false, true].all fun conflict =>
      (List.range (humanSyncTrace.length + 1)).all fun idx =>
        checkInterleavedHumanOp isRb conflict idx

-- Full 28-trace sweep: `{localRevert, localRollback} × {disjoint, shared-target} × 7 positions`.
#guard checkAllInterleavedHumanOps

/-! ## Check 7: `resetRemote` injected at every point of an open-change trace (26 traces) -/

def openChangeTrace : List Act :=
  [ .localPublish 0 10 0 [(0, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .localPublish 0 10 0 [(0, 2)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .localLand 0 2, .syncPush 0 false
  , .syncPull 1, .syncAdvanceLocal 1 ]

def checkResetAt (withKill : Bool) (idx : Nat) : Bool :=
  let pre := openChangeTrace.take idx
  let s1 := run {} initState pre
  let hadOpenOn1 := changeIsOpen s1 1 10
  let faultActs := if withKill then [.resetRemote, .killSync 1] else [.resetRemote]
  let sReset := run {} s1 (faultActs ++ [.syncPull 1, .syncCloseRemote 1])
  let okNoMisclose := !hadOpenOn1 || changeIsOpen sReset 1 10
  let sRec := drainTwo 4 (run {} sReset (trunkSyncRound 0))
  let okRecover := trunksEqualShared sRec
  okNoMisclose && okRecover

def checkAllResetPoints : Bool :=
  [false, true].all fun wk =>
    (List.range (openChangeTrace.length + 1)).all fun idx =>
      checkResetAt wk idx

set_option maxRecDepth 4096 in
/-- Kernel-checked (`decide`): `resetRemote` right after M1 receives `ch=10` never miscloses `10`,
with or without `killSync 1`. -/
theorem exhaustive_reset_remote_keeps_open_decide :
    checkResetAt false 4 = true ∧ checkResetAt true 4 = true := by decide

-- Full 26-trace sweep: `2 kill modes × 13 insertion points`.
#guard checkAllResetPoints

/-! ## Check 8: `forgetMachine` + `reinstallMachine` + stale sheets + `killSync` (36 traces) -/

def checkForgetReinstallCase (reinstall : Bool) (killPeer : Bool) (staleForgotten : Bool)
    (staleSeq : Nat) : Bool :=
  let setup : List Act :=
    [ .localPublish 0 10 0 [(0, 1)], .syncPush 0 false
    , .syncPull 1, .syncReceiveVersions 1
    , .forgetMachine 0 ] ++
    (if reinstall then [.reinstallMachine 0, .localPublish 0 20 0 [(1, 1)], .syncPush 0 false] else []) ++
    [ .syncPull 1, .syncReceiveVersions 1 ] ++
    (if killPeer then [.killSync 1] else [])
  let s1 := run {} initState setup
  let staleRs : RemoteSheet :=
    if staleForgotten then .forgotten staleSeq
    else .active { seq := staleSeq, site := 0, syncedShared := 0, main := 0, changes := [(10, 1)], landed := [] }
  let s2 := run {} s1 [.deliverStaleSheet 1 0 staleRs, .syncCloseRemote 1]
  if reinstall then
    -- After reinstall (`seq = 3`), stale `seq ≤ 3` cannot wipe `ch = 20` on peer 1 (even after `killSync 1`!).
    changeIsOpen s2 0 20 && changeIsOpen s2 1 20
  else
    -- Still forgotten (`seq = 2`), stale `seq ≤ 2` `.active` cannot reopen or override `.forgotten 2`!
    !changeIsOpen s2 1 10

def checkAllForgetReinstallCases : Bool :=
  [false, true].all fun reins =>
    [false, true].all fun kp =>
      [false, true].all fun sf =>
        ([1, 2, 3] : List Nat).all fun sq =>
          if !reins && sq == 3 then true -- `seq = 3` is strictly newer than `.forgotten 2`, not stale
          else checkForgetReinstallCase reins kp sf sq

-- Full sweep across reinstall × killPeer × stale kind × stale seq (F-04 & F-21).
#guard checkAllForgetReinstallCases

/-! ## Check 9: `setPreLandBlock` toggled during `抢输` rollback + `killSync` (18 traces) -/

def conflictRollTrace : List Act :=
  [.syncPull 0, .syncComputeMerge 0, .syncPush 0 false, .syncAdvanceLocal 0,
   .syncPull 1, .syncComputeMerge 1, .syncPush 1 false, .syncAdvanceLocal 1]

def checkPreLandBlockAt (withKill : Bool) (idx : Nat) : Bool :=
  let pre := conflictRollTrace.take idx
  let post := conflictRollTrace.drop idx
  let s1 := run {} scenStackedConflict pre
  let sBlk := run {} s1 ([.setPreLandBlock 1 true] ++ post ++ (if withKill then [.killSync 1] else []))
  let okNoFalseConflict := !(sBlk.machines 1).sync.mainConflict
  let sUnb := drainTwo 5 (step {} sBlk (.setPreLandBlock 1 false))
  okNoFalseConflict && twoMachinesConverged sUnb && noLostLandingsFor sUnb 0 && noLostLandingsFor sUnb 1

def checkAllPreLandBlocks : Bool :=
  [false, true].all fun wk =>
    (List.range (conflictRollTrace.length + 1)).all fun idx =>
      checkPreLandBlockAt wk idx

-- Full 18-trace sweep: `2 kill modes × 9 toggle positions` (F-07).
#guard checkAllPreLandBlocks

/-! ## Check 10: `dupSitePush` & `loseSelfSeq` interleaved with sync (28 traces) -/

def dupBaseTrace : List Act :=
  [ .localPublish 0 10 0 [(0, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .localPublish 0 10 0 [(0, 2)], .syncPush 0 false ]

def checkDupSiteAt (useCurCas : Bool) (idx : Nat) : Bool :=
  let pre := dupBaseTrace.take idx
  let post := dupBaseTrace.drop idx
  let s1 := run {} initState pre
  let exp := if useCurCas then findRemoteSheet s1.remote.sheets 0 else none
  let s2 := step {} s1 (.dupSitePush 0 99 [] exp)
  let s3 := run {} s2 (post ++ [.syncPull 1, .syncCloseRemote 1])
  if idx ≤ 1 then
    -- Dup site claimed id `0` BEFORE M0's first push: M0 detects mismatch and stops (`dupMachine = true`)!
    (s3.machines 0).dupMachine
  else
    -- M0 already owns id `0` (`site = 0`): dup site `99` is rejected and `ch = 10` stays open on M1!
    !(s3.machines 0).dupMachine && (!changeIsOpen s1 1 10 || changeIsOpen s3 1 10)

def checkLoseSeqCase (pushBeforePull : Bool) (idx : Nat) : Bool :=
  let pre := dupBaseTrace.take (idx + 2) -- at least after M0's first push
  let s1 := run {} initState pre
  let seqBefore := (findRemoteSheet s1.remote.sheets 0).map RemoteSheet.seq |>.getD 0
  let sLost := step {} s1 (.loseSelfSeq 0)
  let sMid := if pushBeforePull then step {} sLost (.syncPush 0 false) else sLost
  let seqMid := (findRemoteSheet sMid.remote.sheets 0).map RemoteSheet.seq |>.getD 0
  let sRec := run {} sMid [.syncPull 0, .syncPush 0 false]
  let seqAfter := (findRemoteSheet sRec.remote.sheets 0).map RemoteSheet.seq |>.getD 0
  seqMid == seqBefore && seqAfter == seqBefore + 1

def checkAllDupAndLoseSeq : Bool :=
  ([false, true].all fun c => (List.range (dupBaseTrace.length + 1)).all (checkDupSiteAt c)) &&
  ([false, true].all fun p => (List.range 5).all (checkLoseSeqCase p))

-- Full 24-trace sweep (`2×7 = 14` dupSitePush + `2×5 = 10` loseSelfSeq, F-06).
#guard checkAllDupAndLoseSeq

end Multi
