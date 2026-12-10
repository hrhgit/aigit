import AigitFormal.Multi.Model

/-!
# Multi-machine protocol: five required counterexamples (`docs/multi/testing.md`)

Each counterexample runs the exact same minimal step sequence on a faulty variant (`Cfg` switch
on) and on the fixed protocol (`Cfg` default `{}`), verified by `decide`:

1. `advance_before_push_pollutes_local` / `advance_before_push_diverges` /
   `push_before_advance_converges` (`advanceBeforePush`):
   moving local `main` to the merge commit BEFORE pushing causes a rejected machine to keep an
   orphaned merge commit; two racing machines then endlessly merge each other's merge commits.
2. `keep_first_parent_diverges` / `shared_first_parent_converges` (`keepOwnFirstParent`):
   each machine preserving its own first-parent line causes endless ping-pong merge commits.
3. `close_by_version_ref_wipes_on_reset` / `missing_sheet_keeps_open_on_reset` (`closeByVersionRef`):
   closing remote changes when their version ref disappears wipes all remote changes the instant
   the remote is replaced with an empty repository.
4. `sheet_without_seq_regresses` / `sheet_with_seq_keeps_newer` (`ignoreSheetSeq`):
   ignoring status-sheet `seq` lets a delayed older sheet from a second source regress a remote
   change back to an older version.
5. `no_reenqueue_loses_collateral` / `reenqueue_recovers_collateral` (`skipReenqueue`):
   skipping Step 5 re-enqueue after a lost-race revert permanently loses a collaterally reverted
   landing that would otherwise automatically re-land cleanly.
-/

namespace Multi

/-! ## Helper queries for concrete trace assertions -/

def isMergeCommit (d : Dag) (c : CommitId) : Bool :=
  match d[c]? with
  | some n => match n.kind with | .merge _ => true | _ => false
  | none   => false

def countMergeCommits (d : Dag) : Nat :=
  (List.range d.length).countP (isMergeCommit d)

def changeIsOpen (s : State) (m : MachineId) (ch : ChangeId) : Bool :=
  match findChange (s.machines m).changes ch with
  | some e => e.closed.isNone
  | none   => false

def changeLatestVer (s : State) (m : MachineId) (ch : ChangeId) : Option CommitId :=
  (findChange (s.machines m).changes ch).map (·.latest)

/-! ## Counterexample 1: merge commit advances local main before push -/

/-- Machines 0, 1, 2 land disjoint files (`f1`, `f2`, `f3`). Machine 0 pushes `L0`; then
Machines 1 and 2 both pull `L0` and compute merges against `L0`. Machine 2 pushes first and
wins; Machine 1's push is rejected. Under `advanceBeforePush`, Machine 1 already moved its
local `main` to its orphaned merge commit (`merge(L0, L1)`). -/
def ce1Setup : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .localLand 0 1, .syncPush 0 false
  , .localPublish 1 20 0 [(2, 1)], .localLand 1 3
  , .localPublish 2 30 0 [(3, 1)], .localLand 2 5
  , .syncPull 1, .syncPull 2
  , .syncComputeMerge 1, .syncComputeMerge 2
  , .syncPush 2 false, .syncAdvanceLocal 2
  , .syncPush 1 false, .syncAdvanceLocal 1 ]

/-- After `ce1Setup`, Machine 1 pulls `shared` (= Machine 2's merge `M2`), merges, and pushes:
under `advanceBeforePush`, Machine 1's orphaned merge commit `M1` is permanently embedded in
`shared`'s reachable history (3 merge commits: `M1`, `M2`, `merge(M2, M1)`), whereas under the
fixed protocol only 2 clean merge commits (`M2`, `merge(M2, L1)`) exist in `shared`'s history. -/
def ce1TwoRacers : List Act :=
  ce1Setup ++ [ .syncPull 1, .syncComputeMerge 1, .syncPush 1 false, .syncAdvanceLocal 1 ]

theorem advance_before_push_pollutes_local :
    let sBad := run { advanceBeforePush := true } initState ce1Setup
    let m1Main := (sBad.machines 1).main
    isMergeCommit sBad.dag m1Main = true ∧
    sBad.remote.shared ≠ some m1Main ∧
    sBad.remote.shared.any (fun sh => !isAncestor sBad.dag m1Main sh) = true := by
  decide

theorem advance_before_push_embeds_orphaned_merges :
    let sBad := run { advanceBeforePush := true } initState ce1TwoRacers
    let sOk  := run {} initState ce1TwoRacers
    sBad.remote.shared.any (fun sh =>
      (reachSet sBad.dag sh).countP (isMergeCommit sBad.dag) == 3) = true ∧
    sOk.remote.shared.any (fun sh =>
      (reachSet sOk.dag sh).countP (isMergeCommit sOk.dag) == 2) = true := by
  decide

theorem push_before_advance_converges :
    let s1 := run {} initState ce1Setup
    let s2 := run {} s1
      [ .syncPull 1, .syncComputeMerge 1, .syncPush 1 false, .syncAdvanceLocal 1
      , .syncPull 2, .syncAdvanceLocal 2
      , .syncPull 0, .syncAdvanceLocal 0 ]
    isMergeCommit s1.dag (s1.machines 1).main = false ∧
    (s2.machines 0).main = (s2.machines 1).main ∧
    (s2.machines 1).main = (s2.machines 2).main ∧
    s2.remote.shared = some (s2.machines 0).main := by
  decide

/-! ## Counterexample 2: each machine preserves its own first-parent line -/

def ce2Init : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .localLand 0 1, .syncPush 0 false
  , .localPublish 1 20 0 [(2, 1)], .localLand 1 3
  , .syncPull 1, .syncComputeMerge 1, .syncPush 1 false, .syncAdvanceLocal 1 ]

def ce2Sync (m : MachineId) : List Act :=
  [ .syncPull m, .syncComputeMerge m, .syncPush m false, .syncAdvanceLocal m ]

theorem keep_first_parent_diverges :
    let cfg : Cfg := { keepOwnFirstParent := true }
    let s0 := run cfg initState ce2Init
    let s1 := run cfg s0 (ce2Sync 0)
    let s2 := run cfg s1 (ce2Sync 1)
    let s3 := run cfg s2 (ce2Sync 0)
    countMergeCommits s0.dag < countMergeCommits s1.dag ∧
    countMergeCommits s1.dag < countMergeCommits s2.dag ∧
    countMergeCommits s2.dag < countMergeCommits s3.dag ∧
    (s3.machines 0).main ≠ (s3.machines 1).main := by
  decide

theorem shared_first_parent_converges :
    let s0 := run {} initState ce2Init
    let s1 := run {} s0 (ce2Sync 0)
    let s2 := run {} s1 (ce2Sync 1)
    (s1.machines 0).main = (s1.machines 1).main ∧
    countMergeCommits s1.dag = countMergeCommits s2.dag ∧
    s2.remote.shared = some (s2.machines 0).main := by
  decide

/-! ## Counterexample 3: closing remote changes by missing version ref -/

def ce3Acts : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .resetRemote, .killSync 1
  , .syncPull 1, .syncCloseRemote 1 ]

theorem close_by_version_ref_wipes_on_reset :
    let s := run { closeByVersionRef := true } initState ce3Acts
    changeIsOpen s 0 10 = true ∧
    changeIsOpen s 1 10 = false := by
  decide

theorem missing_sheet_keeps_open_on_reset :
    let s := run {} initState ce3Acts
    changeIsOpen s 0 10 = true ∧
    changeIsOpen s 1 10 = true := by
  decide

/-! ## Counterexample 4: status sheet without sequence number -/

def ce4Acts : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .localPublish 0 10 0 [(1, 2)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .deliverStaleSheet 1 0 { seq := 1, syncedShared := 0, main := 0, entries := [(10, .latest 1)] }
  , .syncReceiveVersions 1 ]

theorem sheet_without_seq_regresses :
    let s := run { ignoreSheetSeq := true } initState ce4Acts
    changeLatestVer s 0 10 = some 2 ∧
    changeLatestVer s 1 10 = some 1 := by
  decide

theorem sheet_with_seq_keeps_newer :
    let s := run {} initState ce4Acts
    changeLatestVer s 0 10 = some 2 ∧
    changeLatestVer s 1 10 = some 2 := by
  decide

/-! ## Counterexample 5: skipping re-enqueue loses a collaterally reverted landing -/

def ce5Acts : List Act :=
  [ .localPublish 1 100 0 [(1, 9), (2, 1)], .localLand 1 1, .syncPush 1 false
  , .localPublish 0 10 0 [(1, 1), (2, 1)], .localLand 0 3
  , .localPublish 0 20 4 [(2, 2), (3, 1)], .localLand 0 5
  , .syncPull 0
  , .syncComputeMerge 0, .syncComputeMerge 0, .syncComputeMerge 0
  , .syncPush 0 false, .syncAdvanceLocal 0, .syncReenqueueReverted 0
  , .syncComputeMerge 0, .syncPush 0 false ]

theorem no_reenqueue_loses_collateral :
    let s := run { skipReenqueue := true } initState ce5Acts
    s.remote.shared.any (fun sh =>
      !liveVersion false s.dag sh 20 5 && treeGet (treeOf s.dag sh) 3 == 0) = true ∧
    (s.machines 0).reqLog.countP (fun r => r.ver == 5) = 1 := by
  decide

theorem reenqueue_recovers_collateral :
    let s := run {} initState ce5Acts
    s.remote.shared.any (fun sh =>
      liveVersion false s.dag sh 20 5 &&
      !liveVersion false s.dag sh 10 3 &&
      treeGet (treeOf s.dag sh) 1 == 9 &&
      treeGet (treeOf s.dag sh) 2 == 2 &&
      treeGet (treeOf s.dag sh) 3 == 1) = true ∧
    (s.machines 0).reqLog.any (fun r => r.ver == 3 && r.outcome == .rejectedConflict) = true := by
  decide

end Multi
