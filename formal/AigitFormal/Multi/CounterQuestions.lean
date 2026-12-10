import AigitFormal.Multi.Counter

/-!
# Multi-machine protocol: executable answers to the four open design questions (Round 2)

Each section constructs a concrete minimal trace (verified by `decide`) first under the draft
rule from `docs/multi/` (reproducing the protocol bug via a `Cfg` toggle) and then under the
fixed protocol (`Cfg` default `{}`), updated for Round 2 (rollback `抢输`, explicit
`localClose .landed`, new `StatusSheet` with `changes` + `landed`, persistent `acceptedSheets`):

1. **Question 1 — Same version landed twice (`naiveDoubleLandRevert`)**:
   `q1_double_land_naive_reverts_shared` vs `q1_double_land_fixed_keeps_shared`, plus
   `q1_post_merge_human_revert_still_reverts`.
2. **Question 2 — Reachable landings vs stricter recognition**:
   `q2_force_push_dropped_pushed_back_ok`, `q2_forged_landing_on_remote_counts`, and
   `q2_forged_revert_on_remote_reverts`.
3. **Question 3 — Lost-race (`抢输`) order and kill-restart holes**:
   * Hole 3-1 (`reenqueueBeforeShared`): `q3_reenqueue_before_shared_loops` vs
     `q3_reenqueue_after_shared_no_extra_revert`.
   * Hole 3-2 (`ignoreSyncOwner`): `q3_other_machine_reenqueues` vs
     `q3_only_creator_reenqueues`.
   * Hole 3-3 (`dedupOnlySameMain`): `q3_same_main_dedup_reasks_after_move` vs
     `q3_reqlog_after_entry_asks_once`.
4. **Question 4 — `landed` entries in status sheets vs `抢输` / reverts**:
   * Hole 4-1 (`neverCloseOnLanding`): `q4_landing_stays_open_forever` vs
     `q4_landing_closes_when_live`.
   * Hole 4-2 (`optimisticOmitLanding`): `q4_optimistic_omit_closes_wrongly` vs
     `q4_keep_landing_until_confirmed_keeps_open`.
   * Hole 4-3 (`closeWithoutSharedCheck`): `q4_stale_sheet_after_revert_closes_wrongly` vs
     `q4_synced_shared_check_keeps_open_until_owner_sees_revert`.
-/

namespace Multi

/-! ## Question 1: Same version landed twice on two machines -/

def q1Acts : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .localLand 1 1, .syncPush 1 false
  , .localPublish 1 20 2 [(1, 2)], .localLand 1 3, .syncPush 1 false
  , .localLand 0 1
  , .syncPull 0, .syncComputeMerge 0, .syncComputeMerge 0
  , .syncPush 0 false, .syncAdvanceLocal 0, .syncReenqueueReverted 0
  , .syncPull 1, .syncAdvanceLocal 1 ]

theorem q1_double_land_naive_reverts_shared :
    let cfg : Cfg := { naiveDoubleLandRevert := true }
    let s := run cfg initState q1Acts
    s.remote.shared.any (fun sh =>
      !liveVersion true s.dag sh 10 1 &&
      treeGet (treeOf s.dag sh) 1 == 2) = true ∧
    (s.machines 0).reqLog.any (fun r => r.ver == 1 && r.outcome == .rejectedConflict) = true := by
  decide

theorem q1_double_land_fixed_keeps_shared :
    let s := run {} initState q1Acts
    s.remote.shared.any (fun sh =>
      liveVersion false s.dag sh 10 1 &&
      (s.machines 0).main == sh &&
      (s.machines 1).main == sh &&
      treeGet (treeOf s.dag sh) 1 == 2) = true ∧
    (s.machines 0).reqLog.any (fun r => r.ver == 1 && r.outcome == .rejectedConflict) = false := by
  decide

def q1PostMergeRevertActs : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .localLand 1 1, .syncPush 1 false
  , .localLand 0 1, .localClose 0 10 .landed
  , .syncPull 0, .syncComputeMerge 0, .syncPush 0 false, .syncAdvanceLocal 0
  , .localRevert 0 3, .syncPush 0 false
  , .syncPull 1, .syncAdvanceLocal 1 ]

theorem q1_post_merge_human_revert_still_reverts :
    let s := run {} initState q1PostMergeRevertActs
    s.remote.shared.any (fun sh =>
      !liveVersion false s.dag sh 10 1 &&
      treeGet (treeOf s.dag sh) 1 == 0 &&
      (s.machines 0).main == sh &&
      (s.machines 1).main == sh) = true ∧
    changeIsOpen s 0 10 = true := by
  decide

/-! ## Question 2: Reachable landings under force-push and forged trailers -/

def q2ForcePushBackActs : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .localLand 0 1, .syncPush 0 false
  , .forcePushRemote 0, .remoteDirectCommit 0 1 [(2, 5)] none
  , .syncPull 0, .syncComputeMerge 0, .syncPush 0 false, .syncAdvanceLocal 0
  , .syncPull 1, .syncAdvanceLocal 1 ]

theorem q2_force_push_dropped_pushed_back_ok :
    let s := run {} initState q2ForcePushBackActs
    s.remote.shared.any (fun sh =>
      liveVersion false s.dag sh 10 1 &&
      treeGet (treeOf s.dag sh) 1 == 1 &&
      treeGet (treeOf s.dag sh) 2 == 5 &&
      (s.machines 0).main == sh &&
      (s.machines 1).main == sh) = true := by
  decide

def q2ForgedLandActs : List Act :=
  [ .localPublish 0 10 0 [(1, 1)]
  , .remoteDirectCommit 0 1 [] (some (.land 10 1))
  , .syncPull 0, .syncAdvanceLocal 0 ]

theorem q2_forged_landing_on_remote_counts :
    let s := run {} initState q2ForgedLandActs
    s.remote.shared.any (fun sh =>
      liveVersion false s.dag sh 10 1 &&
      treeGet (treeOf s.dag sh) 1 == 0) = true ∧
    (s.machines 0).cachedLandings.any (fun r => r.change == 10 && r.ver == 1 && r.live) = true := by
  decide

def q2ForgedRevertActs : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .localLand 0 1, .localClose 0 10 .landed, .syncPush 0 false
  , .remoteDirectCommit 2 1 [] (some (.revert 2))
  , .syncPull 0, .syncAdvanceLocal 0 ]

theorem q2_forged_revert_on_remote_reverts :
    let s := run {} initState q2ForgedRevertActs
    s.remote.shared.any (fun sh =>
      !liveVersion false s.dag sh 10 1 &&
      treeGet (treeOf s.dag sh) 1 == 1) = true ∧
    changeIsOpen s 0 10 = true := by
  decide

/-! ## Question 3: Lost-race (`抢输`) order and kill-restart holes -/

def countSyncReverts (d : Dag) (tip : CommitId) : Nat :=
  (reachSet d tip).countP fun c => (commitSyncRevertTargets d c).isSome

def q3Hole1Acts : List Act :=
  [ .localPublish 1 100 0 [(1, 9)], .localLand 1 1, .syncPush 1 false
  , .localPublish 0 10 0 [(1, 1)], .localLand 0 3
  , .syncPull 0, .syncComputeMerge 0, .killSync 0
  , .syncPull 0, .syncReenqueueReverted 0, .syncComputeMerge 0 ]

theorem q3_reenqueue_before_shared_loops :
    let s := run { reenqueueBeforeShared := true } initState q3Hole1Acts
    countSyncReverts s.dag (s.machines 0).main = 2 ∧
    (s.machines 0).reqLog.countP (fun r => r.ver == 3) = 2 := by
  decide

theorem q3_reenqueue_after_shared_no_extra_revert :
    let sFin := run {} initState
      (q3Hole1Acts ++ [.syncPush 0 false, .syncAdvanceLocal 0, .syncReenqueueReverted 0])
    countSyncReverts sFin.dag (sFin.machines 0).main = 1 ∧
    (sFin.machines 0).reqLog.countP (fun r => r.ver == 3 && r.outcome == .rejectedConflict) = 1 := by
  decide

def q3Hole2Acts : List Act :=
  [ .localPublish 1 100 0 [(1, 9)], .localLand 1 1, .syncPush 1 false
  , .localPublish 0 10 0 [(1, 1)], .localLand 0 3
  , .syncPull 0, .syncComputeMerge 0, .syncComputeMerge 0
  , .syncPush 0 false, .syncAdvanceLocal 0, .syncReenqueueReverted 0
  , .syncPull 1, .syncAdvanceLocal 1, .syncReceiveVersions 1, .syncReenqueueReverted 1 ]

theorem q3_other_machine_reenqueues :
    let s := run { ignoreSyncOwner := true } initState q3Hole2Acts
    (s.machines 1).reqLog.any (fun r => r.ver == 3) = true := by
  decide

theorem q3_only_creator_reenqueues :
    let s := run {} initState q3Hole2Acts
    (s.machines 1).reqLog.any (fun r => r.ver == 3) = false := by
  decide

def q3Hole3Acts : List Act :=
  ce5Acts ++ [.syncReenqueueReverted 0]

theorem q3_same_main_dedup_reasks_after_move :
    let s := run { dedupOnlySameMain := true } initState q3Hole3Acts
    (s.machines 0).reqLog.countP (fun r => r.ver == 3 && r.outcome == .rejectedConflict) = 2 := by
  decide

theorem q3_reqlog_after_entry_asks_once :
    let s := run {} initState q3Hole3Acts
    (s.machines 0).reqLog.countP (fun r => r.ver == 3 && r.outcome == .rejectedConflict) = 1 := by
  decide

/-! ## Question 4: Status sheet `landed` entries vs `抢输` and reverts -/

def q4Hole1Acts : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .localLand 0 1, .localClose 0 10 .landed, .syncPush 0 false
  , .syncPull 1, .syncAdvanceLocal 1, .syncCloseRemote 1
  , .syncPull 1, .syncCloseRemote 1 ]

theorem q4_landing_stays_open_forever :
    let s := run { neverCloseOnLanding := true } initState q4Hole1Acts
    (s.machines 0).main = (s.machines 1).main ∧
    changeIsOpen s 0 10 = false ∧
    changeIsOpen s 1 10 = true := by
  decide

theorem q4_landing_closes_when_live :
    let s := run {} initState q4Hole1Acts
    (s.machines 0).main = (s.machines 1).main ∧
    changeIsOpen s 0 10 = false ∧
    changeIsOpen s 1 10 = false ∧
    (findChange (s.machines 1).changes 10).bind (·.closed) = some .landed := by
  decide

def q4Hole2Acts : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .localPublish 1 100 0 [(1, 9)], .localLand 1 2, .syncPush 1 false
  , .localLand 0 1, .localClose 0 10 .landed, .syncPush 0 false
  , .syncPull 1, .syncCloseRemote 1
  , .syncPull 0, .syncComputeMerge 0, .syncComputeMerge 0, .syncPush 0 false, .syncAdvanceLocal 0
  , .syncPull 1, .syncAdvanceLocal 1, .syncCloseRemote 1 ]

theorem q4_optimistic_omit_closes_wrongly :
    let s := run { optimisticOmitLanding := true } initState q4Hole2Acts
    changeIsOpen s 0 10 = true ∧
    changeIsOpen s 1 10 = false ∧
    (findChange (s.machines 1).changes 10).bind (·.closed) = some .closed := by
  decide

theorem q4_keep_landing_until_confirmed_keeps_open :
    let s := run {} initState q4Hole2Acts
    changeIsOpen s 0 10 = true ∧
    changeIsOpen s 1 10 = true := by
  decide

def q4Hole3Acts : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .syncPull 2, .syncReceiveVersions 2
  , .localLand 0 1, .localClose 0 10 .landed, .syncPush 0 false, .syncAdvanceLocal 0, .syncPush 0 false
  , .syncPull 2, .syncAdvanceLocal 2, .localRevert 2 2, .syncPush 2 false
  , .syncPull 1, .syncAdvanceLocal 1, .syncCloseRemote 1
  , .syncPull 0, .syncAdvanceLocal 0, .localPublish 0 10 3 [(1, 2)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1, .syncCloseRemote 1 ]

theorem q4_stale_sheet_after_revert_closes_wrongly :
    let s := run { closeWithoutSharedCheck := true } initState q4Hole3Acts
    changeIsOpen s 0 10 = true ∧
    changeIsOpen s 1 10 = false := by
  decide

theorem q4_synced_shared_check_keeps_open_until_owner_sees_revert :
    let s := run {} initState q4Hole3Acts
    changeIsOpen s 0 10 = true ∧
    changeIsOpen s 1 10 = true ∧
    changeLatestVer s 0 10 = changeLatestVer s 1 10 := by
  decide

end Multi
