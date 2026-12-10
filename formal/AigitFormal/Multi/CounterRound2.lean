import AigitFormal.Multi.CounterQuestions

/-!
# Multi-machine protocol: Round 2 Counterexamples (F-01, F-02, F-03, F-04, F-06, F-07, Rules 1–7)

Machine-checked (`by decide`) counterexamples for every bug uncovered by the Round 1 review and
for every place where literal wording of the Round 2 rules breaks a required property, each paired
with the minimal fix under default `Cfg` (`{}`):

1. **F-01 / Rule 1 (Path 3a & Path 3b from review §3.4)**:
   under legacy `oneByOneRevert := true`, pure zero-fault sync deadlocks at `mainConflict = true`;
   under `{}` (rollback `抢输`), both converge cleanly.
2. **F-02 / Rule 2 (`reenqueueWithoutMainCatchup`)**:
   without checking `isAncestor sh m.main`, a local landing between `syncPush` and
   `syncAdvanceLocal` causes premature re-enqueue and a second rollback; `{}` waits cleanly.
3. **Rule 6 literal counterexamples (R6-1, R6-2, R6-3) & F-03**:
   * **R6-1 (Review 1.7)**: `literalCloseOnlyKnown := true, keepDaysZero := true` miscloses a
     landed change as `.closed` when `v2` expires before peer receives it; `{}` uses trunk-level
     `changeHasAnyTrunkLiveLanding` and closes `.landed` (reopening cleanly on revert).
   * **R6-2**: `literalCloseStayOnRevertedLanded := true` leaves a `.closed` change stuck open on
     peers while a reverted landing remains in `sheet.landed`; `{}` falls through and closes `.closed`.
   * **R6-3**: `literalCloseAnyLandedEntry := true` prematurely closes `.landed` while a second
     landing of the same change in `sheet.landed` is still unshared; `{}` waits.
   * **F-03**: landing arrives before version while listed in `sheet.landed`; `{}` receives the
     version first and closes `.landed` (never `.closed`).
4. **F-04 (`forgotten` with `seq` + `reinstallMachine`)**:
   `ignoreSheetSeq := true` lets a stale `.forgotten` kill a reinstalled machine's change; `{}`
   ignores it.
5. **F-06 (`dupSitePush`, `dupMachine`, `loseSelfSeq` CAS)**:
   `ignoreSiteAndCas := true` lets a duplicate site overwrite the sheet and misclose changes; `{}`
   rejects `dupSitePush`, stops `dupMachine`, and protects/recovers after `loseSelfSeq`.
6. **F-07 / Rule 7 (`setPreLandBlock`)**:
   pre-land check blocking rollback stops at `preLandBlocked = true, mainConflict = false` and
   converges cleanly once unblocked.
-/

namespace Multi

private def syncRoundTrunk (m : MachineId) : List Act :=
  [.syncPull m, .syncComputeMerge m, .syncPush m false, .syncAdvanceLocal m]

/-! ## 1. F-01 / Rule 1: Path 3a & Path 3b (`oneByOneRevert` deadlocks vs rollback converges) -/

/-- Path 3a (review §3.4): zero `localGitCommit`, zero `localRevert`, zero faults.
Under `oneByOneRevert := true`, M1 reverts L1 (leaving `f0=0`), then reverts L2 (reviving `f0=1`!),
leaving `locals = []` while conflicting on `f0` → permanent `mainConflict = true` (Site 1). -/
def path3aActs : List Act :=
  [ .localPublish 1 10 0 [(0, 1), (2, 1)], .localLand 1 1
  , .localPublish 1 20 2 [(0, 0), (1, 1)], .localLand 1 3
  , .localPublish 0 30 0 [(2, 9)], .localLand 0 5, .syncPush 0 false
  , .syncPull 1, .syncComputeMerge 1
  , .localPublish 0 40 6 [(0, 7), (1, 8)], .localLand 0 8, .syncPush 0 false ] ++
  syncRoundTrunk 1 ++ syncRoundTrunk 1 ++ syncRoundTrunk 1

theorem f01_path3a_oneByOne_deadlocks :
    let s := run { oneByOneRevert := true } initState path3aActs
    (s.machines 1).sync.mainConflict = true ∧
    s.remote.shared = some 9 ∧
    (s.machines 1).main ≠ 9 := by
  decide

theorem f01_path3a_rollback_converges :
    let s := run {} initState path3aActs
    (s.machines 1).sync.mainConflict = false ∧
    s.remote.shared.any (fun sh => (s.machines 1).main == sh) = true := by
  decide

/-- Path 3b (review §3.4): zero `localGitCommit`, zero `localRevert`, zero faults.
Under `oneByOneRevert := true`, M1 reverts L0 first, then attempting to revert L2 hits a
3-way reverse-merge conflict on `f0` with `laterBlockers = []` → permanent `mainConflict = true` (Site 2). -/
def path3bActs : List Act :=
  [ .localPublish 1 10 0 [(0, 1), (1, 1)], .localLand 1 1
  , .localPublish 1 20 2 [(0, 2)], .localLand 1 3
  , .localPublish 1 30 4 [(0, 1), (2, 1)], .localLand 1 5
  , .localPublish 0 40 0 [(1, 9)], .localLand 0 7, .syncPush 0 false
  , .syncPull 1, .syncComputeMerge 1
  , .localPublish 0 50 8 [(2, 8)], .localLand 0 10, .syncPush 0 false ] ++
  syncRoundTrunk 1 ++ syncRoundTrunk 1 ++ syncRoundTrunk 1

theorem f01_path3b_oneByOne_deadlocks :
    let s := run { oneByOneRevert := true } initState path3bActs
    (s.machines 1).sync.mainConflict = true ∧
    s.remote.shared = some 11 ∧
    (s.machines 1).main ≠ 11 := by
  decide

theorem f01_path3b_rollback_converges :
    let s := run {} initState path3bActs
    (s.machines 1).sync.mainConflict = false ∧
    s.remote.shared.any (fun sh => (s.machines 1).main == sh) = true := by
  decide

/-! ## 2. F-02 / Rule 2: Re-enqueue before local main catches up to shared -/

/-- Review §5.3 zero-fault trace: after M0 rolls back `L1=4` → `5`, merges `6 = merge(2,5)`, and
pushes `shared = 6`, a new local landing `L3=8` (based on `5`) occurs BEFORE `syncAdvanceLocal 0`.
`syncAdvanceLocal 0` is a no-op; under `reenqueueWithoutMainCatchup := true`,
`syncReenqueueReverted 0` re-lands `ver 3` on `main = 8` (missing `L0=2`), causing a second rollback! -/
def f02Acts : List Act :=
  [ .localPublish 1 100 0 [(1, 9)], .localLand 1 1, .syncPush 1 false
  , .localPublish 0 10 0 [(1, 1)], .localLand 0 3
  , .syncPull 0, .syncComputeMerge 0, .syncComputeMerge 0, .syncPush 0 false
  , .localPublish 0 20 5 [(2, 1)], .localLand 0 7
  , .syncAdvanceLocal 0, .syncReenqueueReverted 0 ] ++
  syncRoundTrunk 0 ++ syncRoundTrunk 0

private def isLandedOutcome : ReqOutcome → Bool
  | .landed _ => true
  | _         => false

theorem f02_without_main_catchup_double_rollbacks :
    let s := run { reenqueueWithoutMainCatchup := true } initState f02Acts
    countSyncReverts s.dag (s.machines 0).main = 2 ∧
    (s.machines 0).reqLog.countP (fun r => r.ver == 3 && isLandedOutcome r.outcome) = 2 := by
  decide

theorem f02_with_main_catchup_waits_cleanly :
    let s := run {} initState f02Acts
    countSyncReverts s.dag (s.machines 0).main = 1 ∧
    (s.machines 0).reqLog.countP (fun r => r.ver == 3 && isLandedOutcome r.outcome) = 1 ∧
    s.remote.shared.any (fun sh => (s.machines 0).main == sh) = true := by
  decide

/-! ## 3. Rule 6 literal counterexamples (R6-1, R6-2, R6-3) & F-03 -/

/-- **R6-1 (Rule 6 bullet 4 / Review 1.7)**: M0 lands `v2` (`ch=10`), closes `.landed`, and `L2`
expires from `sheet.landed` (`keepDaysZero := true`) before M1 receives `v2` (M1 only knew `v1`).
Under `literalCloseOnlyKnown := true`, M1 sees `changeHasLiveLanding = false` and miscloses `10`
as `.closed`; after M2 reverts `L2`, M0 reopens `10` and publishes `v3`, while M1 refuses to reopen! -/
def r6_1Acts : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .localPublish 0 10 0 [(1, 2)], .localLand 0 2, .localClose 0 10 .landed
  , .syncPush 0 false, .syncAdvanceLocal 0, .syncPush 0 false
  , .syncPull 1, .syncAdvanceLocal 1, .syncCloseRemote 1
  , .localRevert 0 3, .localPublish 0 10 4 [(1, 3)], .syncPush 0 false
  , .syncPull 1, .syncAdvanceLocal 1, .syncReceiveVersions 1, .syncCloseRemote 1 ]

theorem r6_1_literal_only_known_miscloses :
    let s := run { literalCloseOnlyKnown := true, keepDaysZero := true } initState r6_1Acts
    changeIsOpen s 0 10 = true ∧
    changeIsOpen s 1 10 = false ∧
    (findChange (s.machines 1).changes 10).bind (·.closed) = some .closed := by
  decide

theorem r6_1_trunk_live_reopens_and_receives :
    let s := run { keepDaysZero := true } initState r6_1Acts
    changeIsOpen s 0 10 = true ∧
    changeIsOpen s 1 10 = true ∧
    changeLatestVer s 0 10 = changeLatestVer s 1 10 := by
  decide

/-- **R6-2 (Rule 6 bullet 3 / reverted landing kept in `sheet.landed`)**: M0 lands `v1` (`2`),
reverts `2` (`3`), and closes `ch=10` as `.closed`. Because real `aigit-multi/src/landed.rs:101`
retains `2` in `sheet.landed` within `keepDays`, under literal `literalCloseStayOnRevertedLanded`
("否则不动"), M1 keeps `ch=10` stuck open even though both machines are synced to `3`! -/
def r6_2Acts : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .localLand 0 1, .syncPush 0 false
  , .syncPull 1, .syncAdvanceLocal 1
  , .localRevert 0 2, .localClose 0 10 .closed, .syncPush 0 false
  , .syncPull 1, .syncAdvanceLocal 1, .syncCloseRemote 1 ]

theorem r6_2_literal_stay_on_reverted_landed_stuck_open :
    let s := run { literalCloseStayOnRevertedLanded := true } initState r6_2Acts
    (s.machines 0).main = (s.machines 1).main ∧
    changeIsOpen s 0 10 = false ∧
    changeIsOpen s 1 10 = true := by
  decide

theorem r6_2_fallthrough_closes_as_closed :
    let s := run {} initState r6_2Acts
    (s.machines 0).main = (s.machines 1).main ∧
    changeIsOpen s 0 10 = false ∧
    changeIsOpen s 1 10 = false ∧
    (findChange (s.machines 1).changes 10).bind (·.closed) = some .closed := by
  decide

/-- **R6-3 (Rule 6 bullet 3 / multiple landings of same change in `sheet.landed`)**: M0 lands `v1`
(`2`) on shared, then lands `v2` (`6`, conflicting with M1's `4`) locally and closes `ch=10` as
`.landed`; non-atomic push uploads M0's sheet with `landed = [2, 6]` while trunk push fails.
Under `literalCloseAnyLandedEntry := true`, M1 sees `2` live and prematurely closes `10` as
`.landed` before `6` settles! -/
def r6_3Acts : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .localLand 0 1, .syncPush 0 false
  , .syncPull 1, .syncAdvanceLocal 1, .syncReceiveVersions 1
  , .localPublish 1 100 2 [(2, 9)], .localLand 1 3, .syncPush 1 false
  , .localPublish 0 10 2 [(2, 1)], .localLand 0 5, .localClose 0 10 .landed, .syncPush 0 false
  , .syncPull 1, .syncCloseRemote 1 ]

set_option maxHeartbeats 800000 in
theorem r6_3_literal_any_landed_closes_prematurely :
    let s := run { literalCloseAnyLandedEntry := true } initState r6_3Acts
    (findChange (s.machines 1).changes 10).bind (·.closed) = some .landed := by
  decide

set_option maxHeartbeats 800000 in
theorem r6_3_wait_until_all_landed_on_main :
    let s := run {} initState r6_3Acts
    changeIsOpen s 1 10 = true := by
  decide

/-- **F-03**: landing `L2=3` of `v2` arrives on M1's trunk BEFORE `syncReceiveVersions 1`, while
`L2` is still in M0's `sheet.landed`. Under `{}`, `syncCloseRemote 1` receives `v2` from
`sheet.landed` first (Rule 6 bullet 1), promotes `L2`, and closes `10` as `.landed` (not `.closed`). -/
def f03Acts : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .localPublish 0 10 0 [(1, 2)], .localLand 0 2, .localClose 0 10 .landed, .syncPush 0 false
  , .syncPull 1, .syncAdvanceLocal 1, .syncCloseRemote 1 ]

theorem f03_late_version_closes_as_landed_not_closed :
    let s := run {} initState f03Acts
    (s.machines 1).knownVersions.contains 2 = true ∧
    (findChange (s.machines 1).changes 10).bind (·.closed) = some .landed ∧
    (s.machines 1).cachedLandings.any (fun r => r.change == 10 && r.ver == 2 && r.live) = true := by
  decide

/-! ## 4. F-04: `forgotten` with `seq` and `reinstallMachine` -/

def f04Acts : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .forgetMachine 0
  , .reinstallMachine 0
  , .localPublish 0 20 0 [(2, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .deliverStaleSheet 1 0 (.forgotten 2)
  , .syncCloseRemote 1 ]

theorem f04_without_seq_stale_forgotten_kills_reinstalled :
    let s := run { ignoreSheetSeq := true } initState f04Acts
    changeIsOpen s 0 20 = true ∧
    changeIsOpen s 1 20 = false := by
  decide

theorem f04_with_seq_stale_forgotten_ignored :
    let s := run {} initState f04Acts
    changeIsOpen s 0 20 = true ∧
    changeIsOpen s 1 20 = true := by
  decide

/-! ## 5. F-06: Duplicate machine id (`dupSitePush`), `dupMachine` stop, and `loseSelfSeq` CAS -/

/-- Duplicate clone at `site = 99` tries to overwrite M0's remote status sheet with `changes = []`. -/
def f06DupActs : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .dupSitePush 0 99 [] none
  , .syncPull 1, .syncCloseRemote 1 ]

theorem f06_without_site_cas_dup_overwrites_and_miscloses :
    let s := run { ignoreSiteAndCas := true } initState f06DupActs
    changeIsOpen s 0 10 = true ∧
    changeIsOpen s 1 10 = false := by
  decide

theorem f06_with_site_cas_dup_rejected_keeps_open :
    let s := run {} initState f06DupActs
    changeIsOpen s 0 10 = true ∧
    changeIsOpen s 1 10 = true := by
  decide

/-- When a second site (`site = 99`) already occupies machine id `0` on the remote, M0 detects the
site mismatch on `syncPull 0` and halts (`dupMachine = true`) without overwriting the sheet. -/
def f06DetectDupActs : List Act :=
  [ .dupSitePush 0 99 [] none
  , .localPublish 0 10 0 [(1, 1)]
  , .syncPull 0, .syncPush 0 false ]

theorem f06_dup_machine_detected_and_halted :
    let s := run {} initState f06DetectDupActs
    (s.machines 0).dupMachine = true ∧
    (findRemoteSheet s.remote.sheets 0).any (fun rs => match rs with | .active sh => sh.site == 99 | _ => false) = true := by
  decide

/-- Losing local `seq` (`loseSelfSeq 0`): immediate `syncPush` fails CAS (preserving remote `seq=1`),
then `syncPull` recovers `sheetSeq = 1`, and the next `syncPush` cleanly advances to `seq = 2`. -/
def f06LoseSeqActs : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .loseSelfSeq 0
  , .syncPush 0 false ]

theorem f06_lose_seq_cas_protects_and_pull_recovers :
    let sMid := run {} initState f06LoseSeqActs
    let sRec := run {} sMid [.syncPull 0, .syncPush 0 false]
    (findRemoteSheet sMid.remote.sheets 0).map RemoteSheet.seq = some 1 ∧
    (sMid.machines 0).sheetSeq = 1 ∧
    (findRemoteSheet sRec.remote.sheets 0).map RemoteSheet.seq = some 2 ∧
    (sRec.machines 0).sheetSeq = 2 := by
  decide

/-! ## 6. F-07 / Rule 7: `pre-land` check blocking rollback -/

def f07Acts : List Act :=
  [ .localPublish 0 10 0 [(0, 1)], .localLand 0 1, .syncPush 0 false
  , .localPublish 1 20 0 [(0, 2)], .localLand 1 3
  , .setPreLandBlock 1 true
  , .syncPull 1, .syncComputeMerge 1 ]

theorem f07_preland_block_halts_and_unblock_converges :
    let sBlk := run {} initState f07Acts
    let sUnb := run {} sBlk ([.setPreLandBlock 1 false] ++ syncRoundTrunk 1 ++ syncRoundTrunk 1)
    (sBlk.machines 1).sync.preLandBlocked = true ∧
    (sBlk.machines 1).sync.mainConflict = false ∧
    (sUnb.machines 1).sync.preLandBlocked = false ∧
    sUnb.remote.shared.any (fun sh => (sUnb.machines 1).main == sh) = true := by
  decide

end Multi
