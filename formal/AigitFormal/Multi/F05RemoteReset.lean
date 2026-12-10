import AigitFormal.Multi.Counter
import AigitFormal.Multi.Safety

/-!
# Multi-machine protocol: Analysis of `resetRemote` and `forcePushRemote` (F-05)

Characterizes exactly which trunk properties survive and which break after the remote repository
is wiped (`resetRemote`) or force-pushed (`forcePushRemote`):

* **Holds**:
  - Property 1 after repopulation (`shared_append_only_after_reset`): once `remote.shared = some sh`
    is repopulated after a reset/force-push, every subsequent `Act.noForcePush` step keeps
    `remote.shared` append-only.
  - Property 6 (`agreed_landing_records` in `Safety.lean`): holds for ALL reachable states
    including arbitrary `resetRemote` / `forcePushRemote`.
  - Property 7 (`resetRemote_keeps_open` in `Owner.lean`): wiping the remote never closes any
    remote change on any peer (even without `killSync`, because `seenSheets` becomes empty).
  - Clean recovery (`resetRemote_clean_recovers`): if one machine repopulates the empty remote
    without conflicting pushes, other machines converge cleanly.
* **Breaks (explicit `by decide` counterexamples)**:
  - **Property 4 (`定局不动`, `forcePushRemote_breaks_committed_live`)**: `forcePushRemote 0` drops
    a formerly committed landing `L0`, then a conflicting push causes M0 to roll back `L0`.
  - **Property 3 (`落地不丢`, `resetRemote_mainOnly_silent_wipe`)**: after `resetRemote`, a
    `--main-only` peer M2 that holds `L0` on `main` without `v1` in `knownVersions` rolls back
    to `0` with `reverts = []` (matching real `rollback.rs:60` `is_live_landing`), silently wiping
    `L0`'s tree changes while leaving `L0` marked live and never re-enqueueing `v1`!
  - **Property 3 (`落地不丢`, `resetRemote_other_owner_rollback_no_reenqueue`)**: even when M2
    DOES have `v1` in `knownVersions`, M2 tags the rollback commit with `syncBy = some 2`; M0
    ignores `syncBy = some 2` in `syncReenqueueReverted 0`, so M0 never re-enqueues `v1`!
  - **Property 2 (`靠拢`, `forcePushRemote_sideBranch_breaks_converge`)**: `forcePushRemote` onto
    the second parent `L1` of a merge commit `M = [L0, L1]` puts `mergeBase = L1` off
    `firstParentChain M`, so `kernelRollback` refuses (`noop`) and stops at `mainConflict = true`!
-/

namespace Multi

/-- **F-05 (Property 1 still holds after repopulation)**: see `Safety.shared_append_only_after_reset`.
Here we exhibit concrete `decide` counterexamples for Properties 2, 3, and 4 under `resetRemote`
and `forcePushRemote`, plus clean recovery. -/

private def f05SyncTrunk (m : MachineId) : List Act :=
  [.syncPull m, .syncComputeMerge m, .syncPush m false, .syncAdvanceLocal m]

/-- **F-05 breaks Property 4 (`定局不动`)**: `L0=2` was committed to `remote.shared = some 2`,
then `forcePushRemote 0` rewinds the remote to `0`; M1 pushes conflicting `L1=4`, and M0's normal
sync rolls back formerly committed `L0=2` (`liveVersion = false`). -/
def f05ForcePushBreaksProp4Acts : List Act :=
  [ .localPublish 0 10 0 [(0, 1)], .localLand 0 1, .syncPush 0 false
  , .forcePushRemote 0
  , .localPublish 1 20 0 [(0, 2)], .localLand 1 3, .syncPush 1 false ] ++
  f05SyncTrunk 0 ++ f05SyncTrunk 0

theorem forcePushRemote_breaks_committed_live :
    let sBefore := run {} initState [.localPublish 0 10 0 [(0, 1)], .localLand 0 1, .syncPush 0 false]
    let sAfter  := run {} initState f05ForcePushBreaksProp4Acts
    sBefore.remote.shared = some 2 ∧
    liveVersion false sBefore.dag 2 10 1 = true ∧
    sAfter.remote.shared.any (fun sh =>
      !liveVersion false sAfter.dag sh 10 1 &&
      treeGet (treeOf sAfter.dag sh) 0 == 2) = true := by
  decide

/-- **F-05 breaks Property 3 (`落地不丢`, `--main-only` silent wipe)**: M0 commits `L0=2` (`v1`,
`f0=1`) to `shared`; M2 pulls and advances its `main` to `2` WITHOUT receiving `v1` (`knownVersions = []`,
modeling `--main-only`). Then `resetRemote` wipes the remote, M1 pushes conflicting `L1=4` (`f0=2`),
and M2 syncs: M2 rolls back to `0` with `reverts = []` (matching real `rollback.rs:60`), silently
wiping `f0=1` from the tree while leaving `L0=2` marked `liveVersion = true` and never re-enqueueing! -/
def f05MainOnlyWipeActs : List Act :=
  [ .localPublish 0 10 0 [(0, 1)], .localLand 0 1, .syncPush 0 false
  , .syncPull 2, .syncAdvanceLocal 2
  , .resetRemote
  , .localPublish 1 20 0 [(0, 2)], .localLand 1 3, .syncPush 1 false ] ++
  f05SyncTrunk 2 ++ f05SyncTrunk 2 ++
  f05SyncTrunk 0 ++ [.syncPull 0, .syncReenqueueReverted 0]

theorem resetRemote_mainOnly_silent_wipe :
    let s := run {} initState f05MainOnlyWipeActs
    s.remote.shared.any (fun sh =>
      treeGet (treeOf s.dag sh) 0 == 2 &&
      liveVersion false s.dag sh 10 1 &&
      (s.machines 0).main == sh &&
      (s.machines 2).main == sh) = true ∧
    (s.machines 0).reqLog.countP (fun r => r.ver == 1) = 1 := by
  decide

/-- **F-05 breaks Property 3 (`落地不丢`, cross-owner rollback not re-enqueued)**: even when M2
HAS `v1` in `knownVersions`, M2 rolls back M0's `L0=2` with `syncBy = some 2`. After M0 advances
to the new `shared`, `syncReenqueueReverted 0` ignores rollbacks created by machine `2`, so M0
never re-enqueues `v1` (`reqLog` still has only the initial landing)! -/
def f05OtherOwnerRollbackActs : List Act :=
  [ .localPublish 0 10 0 [(0, 1)], .localLand 0 1, .syncPush 0 false
  , .syncPull 2, .syncAdvanceLocal 2, .syncReceiveVersions 2
  , .resetRemote
  , .localPublish 1 20 0 [(0, 2)], .localLand 1 3, .syncPush 1 false ] ++
  f05SyncTrunk 2 ++ f05SyncTrunk 2 ++
  f05SyncTrunk 0 ++ [.syncPull 0, .syncReenqueueReverted 0]

theorem resetRemote_other_owner_rollback_no_reenqueue :
    let s := run {} initState f05OtherOwnerRollbackActs
    s.remote.shared.any (fun sh =>
      !liveVersion false s.dag sh 10 1 &&
      treeGet (treeOf s.dag sh) 0 == 2 &&
      (s.machines 0).main == sh &&
      (s.machines 2).main == sh) = true ∧
    (s.machines 0).reqLog.countP (fun r => r.ver == 1) = 1 := by
  decide

/-- **F-05 breaks Property 2 (`靠拢`, side-branch force-push)**: M0 lands `L0=2` (`f0=1`) and pushes;
M1 lands `L1=4` (`f1=1`), merges `M=5=[2,4]` (`p1=2, p2=4`), and pushes; M2 advances to `5`
(`firstParentChain 5 = [0, 2, 5]`, without `v1` in `knownVersions`). Now someone force-pushes the
remote to the 2nd parent `4` and adds a conflicting commit `6` (`f0=9`, parent `4`):
`mergeBase 6 5 = 4`, which is NOT on `firstParentChain 5`, so `rollbackLostRace` has no valid
first-parent rollback target and M2 permanently stops at `mainConflict = true`! -/
def f05SideBranchForcePushActs : List Act :=
  [ .localPublish 0 10 0 [(0, 1)], .localLand 0 1, .syncPush 0 false
  , .localPublish 1 20 0 [(1, 1)], .localLand 1 3
  , .syncPull 1, .syncComputeMerge 1, .syncPush 1 false, .syncAdvanceLocal 1
  , .syncPull 2, .syncAdvanceLocal 2
  , .forcePushRemote 4
  , .remoteDirectCommit 4 1 [(0, 9)] none
  , .syncPull 2, .syncComputeMerge 2 ]

theorem forcePushRemote_sideBranch_breaks_converge :
    let s := run {} initState f05SideBranchForcePushActs
    (s.machines 2).sync.mainConflict = true ∧
    s.remote.shared = some 6 ∧
    (s.machines 2).main = 5 := by
  decide

/-- **F-05 clean recovery**: after `resetRemote`, if M0 repopulates the empty remote cleanly and
M1 syncs, both converge to the same shared commit with open changes intact. -/
def f05CleanRecoverActs : List Act :=
  [ .localPublish 0 10 0 [(0, 1)], .localLand 0 1, .syncPush 0 false
  , .syncPull 1, .syncAdvanceLocal 1, .syncReceiveVersions 1
  , .resetRemote
  , .syncPull 1, .syncCloseRemote 1 ] ++
  f05SyncTrunk 0 ++ f05SyncTrunk 1

theorem resetRemote_clean_recovers :
    let s := run {} initState f05CleanRecoverActs
    s.remote.shared = some 2 ∧
    (s.machines 0).main = 2 ∧
    (s.machines 1).main = 2 ∧
    changeIsOpen s 0 10 = true ∧
    changeIsOpen s 1 10 = true := by
  decide

end Multi
