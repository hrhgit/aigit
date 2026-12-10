import AigitFormal.Multi.ConvergeFull
import AigitFormal.Multi.OwnerLive
import AigitFormal.Multi.Identity
import AigitFormal.Multi.CounterRound2
import AigitFormal.Multi.F05RemoteReset

/-!
# Multi-machine protocol: Non-vacuous Concrete Reachable Witnesses (Section 二)

Proves that EVERY universal main theorem in Round 2 has non-empty, non-trivial reachable
preconditions, by exhibiting concrete reachable states (`Reach`) and applying the theorems:

* `witness_change_open_follows_owner` (F-16)
* `witness_change_eventually_closes` (F-27)
* `witness_sync_revert_reenqueued_on_converged` & `sync_revert_reenqueued_fails_on_noop` (F-17:
  proves that replacing re-enqueue with a no-op makes the theorem conclusion provably `False`!)
* `witness_committed_version_stays_live_with_other_human_revert` (F-19: `acts` actually executes
  a human `.localRevert` on another change!)
* `witness_committed_version_stays_live_after_reland` (F-27: `(ch, ver)` was human-reverted and
  then re-landed onto `remote.shared`!)
* `witness_fairClean_and_race_progress` (F-18 & F-26: non-trivial diverged conflicting state
  satisfying `FairClean`, `LandedReconciled`, and `race_round_progress_with_losers`!)
* `witness_late_version_recovers_landing` (Property 6)
* `witness_dup_machine_and_loseSelfSeq` (F-06)
-/

namespace Multi

private theorem run_reach_from {cfg : Cfg} {P : Act → Prop} :
    ∀ (acts : List Act) (s : State), Reach cfg P s → (∀ a ∈ acts, P a) → Reach cfg P (run cfg s acts)
  | [], _, hr, _ => hr
  | a :: rest, s, hr, hall =>
    run_reach_from rest (step cfg s a)
      (Reach.step a (hall a (List.Mem.head _)) hr)
      (fun x hx => hall x (List.Mem.tail _ hx))

private theorem run_reach_init {cfg : Cfg} {P : Act → Prop} (acts : List Act)
    (hall : ∀ a ∈ acts, P a) : Reach cfg P (run cfg initState acts) :=
  run_reach_from acts initState Reach.init hall

private theorem nat_le2_cases {n : Nat} (h : n ≤ 2) : n = 0 ∨ n = 1 ∨ n = 2 := by
  match n with
  | 0 => exact Or.inl rfl
  | 1 => exact Or.inr (Or.inl rfl)
  | 2 => exact Or.inr (Or.inr rfl)
  | k + 3 => omega

private theorem nat_lt5_cases {n : Nat} (h : n < 5) : n = 0 ∨ n = 1 ∨ n = 2 ∨ n = 3 ∨ n = 4 := by
  match n with
  | 0 => exact Or.inl rfl
  | 1 => exact Or.inr (Or.inl rfl)
  | 2 => exact Or.inr (Or.inr (Or.inl rfl))
  | 3 => exact Or.inr (Or.inr (Or.inr (Or.inl rfl)))
  | 4 => exact Or.inr (Or.inr (Or.inr (Or.inr rfl)))
  | k + 5 => omega

/-! ## 1. F-16 & F-27: Non-vacuous witnesses for `change_open_follows_owner` & `change_eventually_closes` -/

/-- Concrete reachable state where M0 and M1 are converged on `sh = 0` with `ch = 10` open on both. -/
def witOpenFollowsActs : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1 ]

theorem witness_change_open_follows_owner :
    let s := run {} initState witOpenFollowsActs
    Reach {} (fun a => a.isNormalNoFake = true) s ∧
    ∃ e_ow e_m,
      s.remote.shared = some 0 ∧ (s.machines 0).main = 0 ∧ (s.machines 1).main = 0 ∧
      findChange (s.machines 0).changes 10 = some e_ow ∧ e_ow.owner = 0 ∧ e_ow.closed = none ∧
      findChange (s.machines 1).changes 10 = some e_m ∧ e_m.owner = 0 ∧ e_m.closed = none ∧
      findChange ((run {} s [.syncPull 0, .syncComputeMerge 0, .syncPush 0 false,
                             .syncPull 1, .syncCloseRemote 1]).machines 1).changes 10 = some e_m := by
  have hr : Reach {} (fun a => a.isNormalNoFake = true) (run {} initState witOpenFollowsActs) :=
    run_reach_init witOpenFollowsActs (by
      intro a ha; simp [witOpenFollowsActs] at ha; rcases ha with rfl | rfl | rfl | rfl <;> rfl)
  refine ⟨hr, { id := 10, owner := 0, closed := none, latest := 1, nextVerSeq := 1 },
              { id := 10, owner := 0, closed := none, latest := 1, nextVerSeq := 1 },
    by decide, by decide, by decide, by decide, rfl, rfl, by decide, rfl, rfl, ?_⟩
  exact change_open_follows_owner hr (owner := 0) (m := 1) (sh := 0) (ch := 10)
    (e_ow := { id := 10, owner := 0, closed := none, latest := 1, nextVerSeq := 1 })
    (e_m  := { id := 10, owner := 0, closed := none, latest := 1, nextVerSeq := 1 })
    (by decide) (by decide) (by decide) (by decide)
    (by decide) (by decide) (fun sq h => by
      have h0 : findRemoteSheet (run {} initState witOpenFollowsActs).remote.sheets 0 =
        some (.active { seq := 1, site := 0, syncedShared := 0, main := 0, changes := [(10, 1)], landed := [] }) := by decide
      rw [h0] at h; cases h)
    (by decide) (by decide) (fun sq h => by
      have h1 : findRemoteSheet (run {} initState witOpenFollowsActs).remote.sheets 1 = none := by decide
      rw [h1] at h; cases h)
    (by decide) rfl rfl (by decide) rfl rfl

/-- Concrete reachable state where M0 landed & closed `ch = 10` as `.landed`, both converged on `sh = 2`,
and M1 still has `ch = 10` open. -/
def witEventCloseActs : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .localLand 0 1, .localClose 0 10 .landed, .syncPush 0 false
  , .syncPull 1, .syncAdvanceLocal 1 ]

theorem witness_change_eventually_closes :
    let s := run {} initState witEventCloseActs
    Reach {} (fun a => a.isNormalNoFake = true) s ∧
    s.remote.shared = some 2 ∧ (s.machines 0).main = 2 ∧ (s.machines 1).main = 2 ∧
    changeIsOpen s 0 10 = false ∧ changeIsOpen s 1 10 = true ∧
    ∃ e', findChange ((run {} s [.syncPull 0, .syncComputeMerge 0, .syncPush 0 false,
                                 .syncPull 1, .syncCloseRemote 1]).machines 1).changes 10 = some e' ∧
      e'.closed = some .landed := by
  have hr : Reach {} (fun a => a.isNormalNoFake = true) (run {} initState witEventCloseActs) :=
    run_reach_init witEventCloseActs (by
      intro a ha; simp [witEventCloseActs] at ha
      rcases ha with rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl <;> rfl)
  have hres := change_eventually_closes hr (owner := 0) (m := 1) (sh := 2) (ch := 10)
    (e_ow := { id := 10, owner := 0, closed := some .landed, latest := 1, nextVerSeq := 1 })
    (e_m  := { id := 10, owner := 0, closed := none, latest := 1, nextVerSeq := 1 })
    (reason := .landed)
    (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)
    (fun sq h => by
      have h0 : (findRemoteSheet (run {} initState witEventCloseActs).remote.sheets 0).any
        (fun rs => match rs with | .forgotten _ => true | _ => false) = false := by decide
      rw [h] at h0; cases h0)
    (by decide) (by decide)
    (fun sq h => by
      have h1 : findRemoteSheet (run {} initState witEventCloseActs).remote.sheets 1 = none := by decide
      rw [h1] at h; cases h)
    (by decide) rfl (by decide) rfl rfl
    (fun c ver hanc hcl => by
      have hcLe : c ≤ 2 := isAncestor_le (reach_fullBasicInv hr).dagWf hanc
      rcases nat_le2_cases hcLe with rfl | rfl | rfl
      · have : commitLanding (run {} initState witEventCloseActs).dag 0 = none := by decide
        rw [this] at hcl; cases hcl
      · have : commitLanding (run {} initState witEventCloseActs).dag 1 = none := by decide
        rw [this] at hcl; cases hcl
      · have h2 : commitLanding (run {} initState witEventCloseActs).dag 2 = some (10, 1) := by decide
        rw [h2] at hcl; injection hcl with h1; injection h1 with _ hv; subst hv
        exact ⟨1, 0, 0, by decide, by decide, by decide⟩)
  have htl : changeHasAnyTrunkLiveLanding false (run {} initState witEventCloseActs).dag 2 10 = true := by decide
  rw [htl] at hres
  exact ⟨hr, by decide, by decide, by decide, by decide, by decide, hres⟩

/-! ## 2. F-17: Witness for `sync_revert_reenqueued_on_converged` + No-op Refutation -/

/-- Exact prefix of `ce5Acts` right BEFORE `.syncReenqueueReverted 0`: M0 rolled back collateral
landing `L2=6` (`ch=20, ver=5`) via rollback commit `r=7`, merged `sh=8`, pushed, and advanced. -/
def witReenqueuePrefix : List Act :=
  [ .localPublish 1 100 0 [(1, 9), (2, 1)], .localLand 1 1, .syncPush 1 false
  , .localPublish 0 10 0 [(1, 1), (2, 1)], .localLand 0 3
  , .localPublish 0 20 4 [(2, 2), (3, 1)], .localLand 0 5
  , .syncPull 0, .syncComputeMerge 0, .syncComputeMerge 0
  , .syncPush 0 false, .syncAdvanceLocal 0 ]

theorem witness_sync_revert_reenqueued_on_converged :
    let s := run {} initState witReenqueuePrefix
    Reach {} (fun a => a.isNormal = true) s ∧
    ∃ entryC, entryCommitOnFirstParent s.dag (s.machines 0).main 7 = some entryC ∧
      let s' := doSyncReenqueueReverted {} s 0
      liveVersion false s'.dag (s'.machines 0).main 20 5 = true ∨
      (∃ req ∈ (s'.machines 0).reqLog, req.ver = 5 ∧ isAncestor s'.dag entryC req.mainAt = true) ∨
      (∃ v2 ∈ (s'.machines 0).knownVersions,
        liveVersion false s'.dag (s'.machines 0).main 20 v2 = true ∧
        ∃ rSeq ow' b', commitVersionInfo s'.dag v2 = some (20, rSeq, ow', b') ∧ 1 < rSeq) := by
  have hr : Reach {} (fun a => a.isNormal = true) (run {} initState witReenqueuePrefix) :=
    run_reach_init witReenqueuePrefix (by
      intro a ha; simp [witReenqueuePrefix] at ha
      rcases ha with rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl <;> rfl)
  refine ⟨hr, ?_⟩
  exact sync_revert_reenqueued_on_converged (reach_fullBasicInv hr) (m := 0) (sh := 8) (r := 7) (targetL := 6)
    (ts := [4, 6]) (ch := 20) (ver := 5) (vs := 1) (ow := 0) (base := 4)
    (e := { id := 20, owner := 0, closed := none, latest := 5, nextVerSeq := 1 })
    (by decide) (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)
    (by decide) (by decide) (by decide) (by decide) rfl

/-- **F-17 No-op refutation**: on the EXACT SAME reachable state `s := run {} initState witReenqueuePrefix`,
replacing `doSyncReenqueueReverted {}` by a no-op (`doSyncReenqueueReverted { skipReenqueue := true } s 0 = s`)
makes the post-step conclusion of `sync_revert_reenqueued_on_converged` provably `False`! -/
theorem sync_revert_reenqueued_fails_on_noop :
    let s := run {} initState witReenqueuePrefix
    let sNoop := doSyncReenqueueReverted { skipReenqueue := true } s 0
    sNoop = s ∧
    entryCommitOnFirstParent s.dag (s.machines 0).main 7 = some 8 ∧
    ¬ (liveVersion false sNoop.dag (sNoop.machines 0).main 20 5 = true ∨
       (∃ req ∈ (sNoop.machines 0).reqLog, req.ver = 5 ∧ isAncestor sNoop.dag 8 req.mainAt = true) ∨
       (∃ v2 ∈ (sNoop.machines 0).knownVersions,
         liveVersion false sNoop.dag (sNoop.machines 0).main 20 v2 = true ∧
         ∃ rSeq ow' b', commitVersionInfo sNoop.dag v2 = some (20, rSeq, ow', b') ∧ 1 < rSeq)) := by
  have hnoop : doSyncReenqueueReverted { skipReenqueue := true } (run {} initState witReenqueuePrefix) 0 =
      run {} initState witReenqueuePrefix := by unfold doSyncReenqueueReverted; simp
  refine ⟨hnoop, by decide, ?_⟩
  rw [hnoop]
  rintro (h1 | ⟨req, hreq, hv, hanc⟩ | ⟨v2, hv2, hlv2, _, _, _, _, _⟩)
  · have hf : liveVersion false (run {} initState witReenqueuePrefix).dag
        ((run {} initState witReenqueuePrefix).machines 0).main 20 5 = false := by decide
    rw [hf] at h1; cases h1
  · have hno : ((run {} initState witReenqueuePrefix).machines 0).reqLog.any
        (fun r => r.ver == 5 && isAncestor (run {} initState witReenqueuePrefix).dag 8 r.mainAt) = false := by decide
    have htrue : ((run {} initState witReenqueuePrefix).machines 0).reqLog.any
        (fun r => r.ver == 5 && isAncestor (run {} initState witReenqueuePrefix).dag 8 r.mainAt) = true :=
      List.any_eq_true.mpr ⟨req, hreq, by rw [Bool.and_eq_true, beq_iff_eq]; exact ⟨hv, hanc⟩⟩
    rw [hno] at htrue; cases htrue
  · have hno : ((run {} initState witReenqueuePrefix).machines 0).knownVersions.any
        (fun v => liveVersion false (run {} initState witReenqueuePrefix).dag
          ((run {} initState witReenqueuePrefix).machines 0).main 20 v) = false := by decide
    have htrue : ((run {} initState witReenqueuePrefix).machines 0).knownVersions.any
        (fun v => liveVersion false (run {} initState witReenqueuePrefix).dag
          ((run {} initState witReenqueuePrefix).machines 0).main 20 v) = true :=
      List.any_eq_true.mpr ⟨v2, hv2, hlv2⟩
    rw [hno] at htrue; cases htrue

/-! ## 3. F-19 & F-27: Witnesses for `committed_version_stays_live_run` -/

/-- State with TWO committed landings on `sh = 4`: `(10, 1)` at commit `2` and `(20, 3)` at commit `4`.
Running `[.localRevert 0 4, .syncPush 0 false]` ACTUALLY human-reverts `(20, 3)` while keeping `(10, 1)` live! -/
def witOtherHumanRevInit : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .localLand 0 1, .syncPush 0 false
  , .localPublish 0 20 2 [(2, 1)], .localLand 0 3, .syncPush 0 false ]

theorem witness_committed_version_stays_live_with_other_human_revert :
    let s := run {} initState witOtherHumanRevInit
    let acts : List Act := [.localRevert 0 4, .syncPush 0 false]
    Reach {} (fun a => a.isNormal = true) s ∧
    ∃ newSh, (run {} s acts).remote.shared = some newSh ∧
      liveVersion false (run {} s acts).dag newSh 10 1 = true ∧
      liveVersion false (run {} s acts).dag newSh 20 3 = false := by
  have hr : Reach {} (fun a => a.isNormal = true) (run {} initState witOtherHumanRevInit) :=
    run_reach_init witOtherHumanRevInit (by
      intro a ha; simp [witOtherHumanRevInit] at ha
      rcases ha with rfl | rfl | rfl | rfl | rfl | rfl <;> rfl)
  have hnhr : noUnsharedHumanRevertOf (run {} initState witOtherHumanRevInit).dag 4 10 1 := by
    intro r t hrt _
    by_cases hrLt : r < (run {} initState witOtherHumanRevInit).dag.length
    · have hlen : (run {} initState witOtherHumanRevInit).dag.length = 5 := by decide
      rw [hlen] at hrLt
      have hempty : commitRevertTargets (run {} initState witOtherHumanRevInit).dag r = [] := by
        rcases nat_lt5_cases hrLt with rfl | rfl | rfl | rfl | rfl <;> decide
      exfalso; rw [hempty] at hrt; cases hrt
    · exfalso; unfold commitRevertTargets at hrt
      rw [List.getElem?_eq_none (Nat.le_of_not_lt hrLt)] at hrt; cases hrt
  have hacts : NoHumanRevertOfVerInRun (run {} initState witOtherHumanRevInit) 10 1 [.localRevert 0 4, .syncPush 0 false] := by
    refine ⟨⟨rfl, (fun m lc h => by injection h with _ hlc; subst hlc; decide),
             (fun m tgt h => by cases h)⟩,
            ⟨⟨rfl, (fun _ _ h => by cases h), (fun _ _ h => by cases h)⟩, trivial⟩⟩
  have ⟨newSh, hnew, hlive⟩ := committed_version_stays_live_run hr (by decide) (by decide) hnhr _ hacts
  have hshEq : newSh = 5 := by
    have h5 : (run {} (run {} initState witOtherHumanRevInit) [.localRevert 0 4, .syncPush 0 false]).remote.shared = some 5 := by decide
    rw [h5] at hnew; injection hnew with h; exact h.symm
  exact ⟨hr, newSh, hnew, hlive, by rw [hshEq]; decide⟩

/-- **F-27**: `(10, 1)` was landed (`2`), human-reverted (`3`), pushed, AND re-landed (`4`) onto
`remote.shared = some 4`. Despite the earlier human revert `3` in `s.dag`, `noUnsharedHumanRevertOf`
STILL holds because `isAncestor 3 4 = true`! -/
def witRelandActs : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .localLand 0 1, .syncPush 0 false
  , .localRevert 0 2, .syncPush 0 false
  , .localLand 0 1, .syncPush 0 false ]

theorem witness_committed_version_stays_live_after_reland :
    let s := run {} initState witRelandActs
    Reach {} (fun a => a.isNormal = true) s ∧
    s.remote.shared = some 4 ∧
    liveVersion false s.dag 4 10 1 = true ∧
    noUnsharedHumanRevertOf s.dag 4 10 1 ∧
    isHumanCommit s.dag 3 = true ∧
    2 ∈ commitRevertTargets s.dag 3 := by
  have hr : Reach {} (fun a => a.isNormal = true) (run {} initState witRelandActs) :=
    run_reach_init witRelandActs (by
      intro a ha; simp [witRelandActs] at ha
      rcases ha with rfl | rfl | rfl | rfl | rfl | rfl | rfl <;> rfl)
  refine ⟨hr, by decide, by decide, ?_, by decide, by decide⟩
  intro r t hrt _
  by_cases hrLt : r < (run {} initState witRelandActs).dag.length
  · have hlen : (run {} initState witRelandActs).dag.length = 5 := by decide
    rw [hlen] at hrLt
    rcases nat_lt5_cases hrLt with rfl | rfl | rfl | rfl | rfl
    · left; decide
    · exfalso; have h0 : commitRevertTargets (run {} initState witRelandActs).dag 1 = [] := by decide
      rw [h0] at hrt; cases hrt
    · left; decide
    · left; decide
    · left; decide
  · exfalso; unfold commitRevertTargets at hrt
    rw [List.getElem?_eq_none (Nat.le_of_not_lt hrLt)] at hrt; cases hrt

/-! ## 4. F-18 & F-26: Non-trivial diverged conflicting witness for `FairClean` & `race_round_progress_with_losers` -/

/-- Non-trivial diverged conflicting state: M0 landed `f0 = 1` (`L0 = 2`, pushed `shared = 2`),
M1 landed `f0 = 2` (`L1 = 4`, unshared, conflicting with `L0 = 2`). Satisfies `FairClean s [0, 1]`,
`∀ m ∈ [0, 1], LandedReconciled s m`, AND all preconditions of `race_round_progress_with_losers`! -/
def witDivergedConflictActs : List Act :=
  [ .localPublish 0 10 0 [(0, 1)], .localLand 0 1, .syncPush 0 false
  , .localPublish 1 20 0 [(0, 2)], .localLand 1 3 ]

private theorem witDiv_other_machine {m : MachineId} (h0 : m ≠ 0) (h1 : m ≠ 1) :
    (run {} initState witDivergedConflictActs).machines m = initState.machines m := by
  have hkl : ∀ (s : State) (k : MachineId) (v : CommitId), m ≠ k →
      (kernelLandVersion {} s k v).machines m = s.machines m := by
    intro s k v hne; unfold kernelLandVersion; dsimp only
    split; · rfl
    cases commitVersionInfo s.dag v with
    | none => rfl
    | some info =>
      dsimp only
      cases findChange (s.machines k).changes info.1 with
      | none => rfl
      | some _ =>
        dsimp only; split; · rfl
        split; · rfl
        split; · rfl
        split; · rfl
        cases merge3Tree (treeOf s.dag info.2.2.2) (treeOf s.dag v) (treeOf s.dag (s.machines k).main) with
        | conflict _ => simp [updMachine_other hne]
        | ok _ => dsimp only; split <;> simp [updMachine_other hne]
  have hpub : ∀ (s : State) (k : MachineId) ch base ed, m ≠ k →
      (doLocalPublish {} s k ch base ed).machines m = s.machines m := by
    intro s k ch base ed hne; unfold doLocalPublish; dsimp only
    split; · rfl
    cases findChange (s.machines k).changes ch with
    | none => simp [updMachine_other hne]
    | some _ =>
      dsimp only
      split
      · rfl
      · simp [updMachine_other hne]
  have hpush : ∀ (s : State) (k : MachineId), m ≠ k →
      (doSyncPush {} s k false).machines m = s.machines m := by
    intro s k hne; unfold doSyncPush; dsimp only
    split; · rfl
    split; · simp [updMachine_other hne]
    split <;> simp [updMachine_other hne]
  unfold witDivergedConflictActs run
  simp only [List.foldl_cons, List.foldl_nil]
  change (kernelLandVersion {} _ 1 3).machines m = _
  rw [hkl _ 1 3 h1]
  change (doLocalPublish {} _ 1 20 0 [(0, 2)]).machines m = _
  rw [hpub _ 1 20 0 [(0, 2)] h1]
  change (doSyncPush {} _ 0 false).machines m = _
  rw [hpush _ 0 h0]
  change (kernelLandVersion {} _ 0 1).machines m = _
  rw [hkl _ 0 1 h0]
  change (doLocalPublish {} initState 0 10 0 [(0, 1)]).machines m = _
  exact hpub initState 0 10 0 [(0, 1)] h0

theorem witness_fairClean_and_race_progress :
    let s := run {} initState witDivergedConflictActs
    Reach {} (fun a => a.isNormal = true) s ∧
    s.remote.shared = some 2 ∧ (s.machines 0).main = 2 ∧ (s.machines 1).main = 4 ∧
    FairClean s [0, 1] ∧
    (∀ m ∈ ([0, 1] : List MachineId), LandedReconciled s m) ∧
    (∃ n ≤ machineWork s.dag 2 (s.machines 1).main (s.machines 1).knownVersions + 1,
      let s' := run {} s (List.replicate n (trunkSyncRound 1)).flatten
      TrunkInv s' ∧ ∃ sh', s'.remote.shared = some sh' ∧
        sh' ≠ 2 ∧ isAncestor s'.dag 2 sh' = true) := by
  have hr : Reach {} (fun a => a.isNormal = true) (run {} initState witDivergedConflictActs) :=
    run_reach_init witDivergedConflictActs (by
      intro a ha; simp [witDivergedConflictActs] at ha
      rcases ha with rfl | rfl | rfl | rfl | rfl <;> rfl)
  have ht : TrunkInv (run {} initState witDivergedConflictActs) := reach_trunkInv hr
  have hmReady : ∀ m ∈ ([0, 1] : List MachineId),
      machineReady (run {} initState witDivergedConflictActs) m ∧
      ((run {} initState witDivergedConflictActs).machines m).preLandBlocksRollback = false := by
    intro m hm; simp only [List.mem_cons, List.not_mem_nil, or_false] at hm
    rcases hm with rfl | rfl
    · refine ⟨⟨by decide, by decide, by decide, fun rs hrs => ?_⟩, by decide⟩
      have h0 : findRemoteSheet (run {} initState witDivergedConflictActs).remote.sheets 0 =
        some (.active { seq := 1, site := 0, syncedShared := 2, main := 2, changes := [(10, 1)],
                        landed := [{ landCommit := 2, change := 10, ver := 1 }] }) := by decide
      rw [h0] at hrs; injection hrs with hrs; subst hrs; exact ⟨_, rfl, by decide⟩
    · refine ⟨⟨by decide, by decide, by decide, fun rs hrs => ?_⟩, by decide⟩
      have h1 : findRemoteSheet (run {} initState witDivergedConflictActs).remote.sheets 1 = none := by decide
      rw [h1] at hrs; cases hrs
  have hfc : FairClean (run {} initState witDivergedConflictActs) [0, 1] := by
    refine ⟨ht, ?_, ?_, ?_, hmReady, ?_⟩
    · intro remSh m1 m2 c hsh hne ha1 ha2
      have hrem : remSh = 2 := by
        have h0 : (run {} initState witDivergedConflictActs).remote.shared = some 2 := by decide
        rw [h0] at hsh; injection hsh with h; exact h.symm
      subst hrem
      have hlen : (run {} initState witDivergedConflictActs).dag.length = 5 := by decide
      have hcLt : c < 5 := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf ha1) (by rw [← hlen]; exact ht.mainLt m1)
      have hmainOf : ∀ m, ((run {} initState witDivergedConflictActs).machines m).main = 0 ∨ m = 0 ∨ m = 1 := fun m => by
        by_cases h0 : m = 0; · exact Or.inr (Or.inl h0)
        by_cases h1 : m = 1; · exact Or.inr (Or.inr h1)
        left; rw [witDiv_other_machine h0 h1]; rfl
      rcases nat_lt5_cases hcLt with rfl | rfl | rfl | rfl | rfl
      · decide
      · exfalso
        rcases hmainOf m1 with hm0 | rfl | rfl
        · rw [hm0] at ha1; exact absurd ha1 (by decide)
        · have hm0 : ((run {} initState witDivergedConflictActs).machines 0).main = 2 := by decide
          rw [hm0] at ha1; exact absurd ha1 (by decide)
        · have hm0 : ((run {} initState witDivergedConflictActs).machines 1).main = 4 := by decide
          rw [hm0] at ha1; exact absurd ha1 (by decide)
      · decide
      · exfalso
        rcases hmainOf m1 with hm0 | rfl | rfl
        · rw [hm0] at ha1; exact absurd ha1 (by decide)
        · have hm0 : ((run {} initState witDivergedConflictActs).machines 0).main = 2 := by decide
          rw [hm0] at ha1; exact absurd ha1 (by decide)
        · have hm0 : ((run {} initState witDivergedConflictActs).machines 1).main = 4 := by decide
          rw [hm0] at ha1; exact absurd ha1 (by decide)
      · exfalso
        have hcr : ∀ m, isAncestor (run {} initState witDivergedConflictActs).dag 4
            ((run {} initState witDivergedConflictActs).machines m).main = true → m = 1 := fun m ha => by
          rcases hmainOf m with hm0 | rfl | rfl
          · rw [hm0] at ha; exact absurd ha (by decide)
          · have hm0 : ((run {} initState witDivergedConflictActs).machines 0).main = 2 := by decide
            rw [hm0] at ha; exact absurd ha (by decide)
          · rfl
        exact hne ((hcr m1 ha1).trans (hcr m2 ha2).symm)
    · intro m remSh sh0 c hsh hls _ ha2
      by_cases h0 : m = 0
      · subst h0
        have hls0 : ((run {} initState witDivergedConflictActs).machines 0).sync.lastShared = some 2 := by decide
        have hr0 : (run {} initState witDivergedConflictActs).remote.shared = some 2 := by decide
        have heq : remSh = sh0 := Option.some.inj ((hsh.symm.trans hr0).trans (hls0.symm.trans hls))
        rw [← heq]; exact ha2
      · by_cases h1 : m = 1
        · subst h1
          have hls1 : ((run {} initState witDivergedConflictActs).machines 1).sync.lastShared = none := by decide
          rw [hls1] at hls; cases hls
        · rw [witDiv_other_machine h0 h1] at hls; cases hls
    · intro m mc remSh _ hpm _ _
      by_cases h0 : m = 0
      · subst h0; have hpm0 : ((run {} initState witDivergedConflictActs).machines 0).sync.pendingMerge = none := by decide
        rw [hpm0] at hpm; cases hpm
      · by_cases h1 : m = 1
        · subst h1; have hpm1 : ((run {} initState witDivergedConflictActs).machines 1).sync.pendingMerge = none := by decide
          rw [hpm1] at hpm; cases hpm
        · rw [witDiv_other_machine h0 h1] at hpm; cases hpm
    · intro sh hsh m hm
      have hrem : sh = 2 := by
        have h0 : (run {} initState witDivergedConflictActs).remote.shared = some 2 := by decide
        rw [h0] at hsh; injection hsh with h; exact h.symm
      subst hrem
      simp only [List.mem_cons, List.not_mem_nil, or_false] at hm
      rcases hm with rfl | rfl
      · decide
      · decide
  have hrec : ∀ m ∈ ([0, 1] : List MachineId), LandedReconciled (run {} initState witDivergedConflictActs) m := by
    intro m hm e he hcl
    simp only [List.mem_cons, List.not_mem_nil, or_false] at hm
    rcases hm with rfl | rfl
    · have hc0 : ((run {} initState witDivergedConflictActs).machines 0).changes =
        [{ id := 10, owner := 0, closed := none, latest := 1, nextVerSeq := 1 }] := by decide
      rw [hc0, List.mem_singleton] at he; subst he; cases hcl
    · have hc1 : ((run {} initState witDivergedConflictActs).machines 1).changes =
        [{ id := 20, owner := 1, closed := none, latest := 3, nextVerSeq := 1 }] := by decide
      rw [hc1, List.mem_singleton] at he; subst he; cases hcl
  exact ⟨hr, by decide, by decide, by decide, hfc, hrec,
    race_round_progress_with_losers ht (by decide) (hmReady 1 (by simp)).1 (by decide) (by decide) (by decide)⟩

/-! ## 5. Property 6 (`late_version_recovers_landing`) & F-06 witnesses -/

def witLateVerActs : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .localLand 0 1, .syncPush 0 false
  , .syncPull 1, .syncAdvanceLocal 1 ]

theorem witness_late_version_recovers_landing :
    let s := run {} initState witLateVerActs
    Reach {} (fun a => a.isNormal = true) s ∧
    (s.machines 1).knownVersions.contains 1 = false ∧
    let s' := doSyncReceiveVersions {} s 1
    1 ∈ (s'.machines 1).knownVersions ∧
    (s'.machines 1).cachedLandings.find? (fun r => r.ver == 1) =
      some { ver := 1, change := 10,
             live := liveVersion false s'.dag (s'.machines 1).main 10 1,
             commits := landingCommitsFor s'.dag (s'.machines 1).main 10 1 } := by
  have hr : Reach {} (fun a => a.isNormal = true) (run {} initState witLateVerActs) :=
    run_reach_init witLateVerActs (by
      intro a ha; simp [witLateVerActs] at ha; rcases ha with rfl | rfl | rfl | rfl | rfl <;> rfl)
  exact ⟨hr, by decide, late_version_recovers_landing (reach_fullBasicInv hr)
    (m := 1) (vr := { owner := 0, change := 10, ver := 1 }) (ch := 10) (vs := 1) (owner := 0) (base := 0)
    (by decide) (by decide) (by decide) (by decide) (by decide) rfl (by decide) (by decide) (by decide) (by decide)
    (fun e hfc => by
      have h0 : findChange ((run {} initState witLateVerActs).machines 1).changes 10 = none := by decide
      rw [h0] at hfc; cases hfc)⟩

theorem witness_dup_machine_and_loseSelfSeq :
    let sDup := run {} initState [.dupSitePush 0 99 [] none]
    let sSeq := run {} initState [.localPublish 0 10 0 [(1, 1)], .syncPush 0 false]
    ((doSyncPull {} sDup 0).remote = sDup.remote ∧ ((doSyncPull {} sDup 0).machines 0).dupMachine = true) ∧
    (let s1 := doLoseSelfSeq sSeq 0
     (doSyncPush {} s1 0 false).remote.sheets = sSeq.remote.sheets ∧
     ((doSyncPull {} s1 0).machines 0).sheetSeq = 1 ∧
     ∃ sh', findRemoteSheet (doSyncPush {} (doSyncPull {} s1 0) 0 false).remote.sheets 0 = some (.active sh') ∧
       sh'.seq = 2) := by
  have hd := dup_machine_detected_no_overwrite (s := run {} initState [.dupSitePush 0 99 [] none])
    (m := 0) (sh := { seq := 1, site := 99, syncedShared := 0, main := 0, changes := [], landed := [] })
    (by decide) (by decide) (by decide) (by decide)
  have hl := loseSelfSeq_cas_protects_and_pull_recovers
    (s := run {} initState [.localPublish 0 10 0 [(1, 1)], .syncPush 0 false]) (m := 0)
    (sh := { seq := 1, site := 0, syncedShared := 0, main := 0, changes := [(10, 1)], landed := [] })
    (by decide) (by decide) (by decide) (by decide) (by decide)
  exact ⟨hd.2.1, (hl.1 false).1, hl.2.1, hl.2.2.2⟩

end Multi
