import AigitFormal.Multi.OwnerSheet

/-!
# Multi-machine protocol: Property 7 Liveness & F-16 / F-27 (`OwnerLive.lean`)

Rewrites `change_open_follows_owner` (F-16) on `Reach {} (fun a => a.isNormalNoFake = true) s`
with ZERO unproven `huniqOw`/`hseq`/internal-sync hypotheses, and proves `change_eventually_closes`
(F-27: closed changes on the owner eventually close on every converged peer with the exact right
`CloseReason`).
-/

namespace Multi

/-- **Property 7 / F-16 (`change_open_follows_owner`, on reachable states)**:
From ANY reachable state (`Reach {} isNormalNoFake`) where `owner` and `m` (`owner ≠ m`) are
converged on `sh` (online, not forgotten), if `ch` is open on `owner` and open on `m`, running
`[syncPull owner, syncComputeMerge owner, syncPush owner false, syncPull m, syncCloseRemote m]`
keeps `ch` OPEN on `m`. (Zero unproven `huniqOw`, `hseq`, or internal sync hypotheses!) -/
theorem change_open_follows_owner {s : State}
    (hr : Reach {} (fun a => a.isNormalNoFake = true) s)
    {owner m : MachineId} {sh : CommitId} {ch : ChangeId}
    {e_ow e_m : ChangeEntry}
    (hne : owner ≠ m)
    (hrem : s.remote.shared = some sh)
    (howMain : (s.machines owner).main = sh)
    (hmMain : (s.machines m).main = sh)
    (honOw : (s.machines owner).online = true)
    (hfgOw : (s.machines owner).forgotten = false)
    (hnotRemFOw : ∀ sq, findRemoteSheet s.remote.sheets owner ≠ some (.forgotten sq))
    (honM : (s.machines m).online = true)
    (hfgM : (s.machines m).forgotten = false)
    (hnotRemFM : ∀ sq, findRemoteSheet s.remote.sheets m ≠ some (.forgotten sq))
    (hfindOw : findChange (s.machines owner).changes ch = some e_ow)
    (howOwn : e_ow.owner = owner) (howOpen : e_ow.closed = none)
    (hfindM : findChange (s.machines m).changes ch = some e_m)
    (hmOwn : e_m.owner = owner) (hmOpen : e_m.closed = none) :
    let acts := [.syncPull owner, .syncComputeMerge owner, .syncPush owner false,
                 .syncPull m, .syncCloseRemote m]
    findChange ((run {} s acts).machines m).changes ch = some e_m := by
  have hp := push_pull_installs_sheet hr hne hrem howMain hmMain honOw hfgOw hnotRemFOw honM hfgM hnotRemFM
  let s4 := run {} s [.syncPull owner, .syncComputeMerge owner, .syncPush owner false, .syncPull m]
  let sheet := buildStatusSheetAt {} s.dag owner
    { (s.machines owner) with sync := { (s.machines owner).sync with lastShared := some sh } }
    ((inspectSelfSheet {} s owner (s.machines owner)).1.sheetSeq + 1)
  have hp' : s4.dag = s.dag ∧ s4.remote.shared = some sh ∧ (s4.machines m).main = sh ∧
      (s4.machines m).changes = (s.machines m).changes ∧ (s4.machines m).knownVersions = (s.machines m).knownVersions ∧
      (s4.machines m).online = true ∧ (s4.machines m).forgotten = false ∧ (s4.machines m).dupMachine = false ∧
      (s4.machines m).sync.lastShared = some sh ∧ sheet.syncedShared = sh ∧
      findRemoteSheet (s4.machines m).seenSheets owner = some (.active sheet) ∧
      findRemoteSheet (s4.machines m).acceptedSheets owner = some (.active sheet) := hp
  have hmemOw : e_ow ∈ (s.machines owner).changes := List.mem_of_find?_eq_some hfindOw
  have hidOw : e_ow.id = ch := beq_iff_eq.mp (List.find?_some (p := fun e : ChangeEntry => e.id == ch) hfindOw)
  have hidM : e_m.id = ch := beq_iff_eq.mp (List.find?_some (p := fun e : ChangeEntry => e.id == ch) hfindM)
  have hshAny : sheet.changes.any (fun p => p.1 == ch) = true := by
    rw [List.any_eq_true]; refine ⟨(ch, e_ow.latest), ?_, beq_self_eq_true ch⟩
    dsimp only [sheet]; unfold buildStatusSheetAt; dsimp only
    rw [List.mem_filterMap]; refine ⟨e_ow, hmemOw, ?_⟩
    simp [howOwn, howOpen, hidOw]
  change findChange ((doSyncCloseRemote {} s4 m).machines m).changes ch = some e_m
  unfold doSyncCloseRemote
  simp only [hp'.2.2.2.2.2.2.1, hp'.2.2.2.2.2.2.2.1, hp'.2.2.2.2.2.1, Bool.or_false,
    Bool.false_eq_true, ↓reduceIte, updMachine_same]
  rw [findChange_map_id (fun x => closeOneChange_id {} s4 m _ x)]
  let ms1 := (s4.machines m).acceptedSheets.foldl (fun acc x =>
    if x.1 == m || (findRemoteSheet acc.seenSheets x.1).isNone then acc
    else match x.2 with | .forgotten _ => acc | .active sh0 => receiveLandedFromSheet {} s4.dag m acc sh0 false)
    (s4.machines m)
  have hpre := preReceive_fold_props s4.dag m hmOpen (s4.machines m).acceptedSheets (s4.machines m) (hp'.2.2.2.1.symm ▸ hfindM)
  change Option.map (closeOneChange {} s4 m ms1) (findChange ms1.changes ch) = some e_m
  have hpre' : ms1.main = (s4.machines m).main ∧ ms1.seenSheets = (s4.machines m).seenSheets ∧
      ms1.acceptedSheets = (s4.machines m).acceptedSheets ∧ ms1.sync = (s4.machines m).sync ∧
      findChange ms1.changes ch = some e_m :=
    ⟨hpre.1, hpre.2.1, hpre.2.2.1, hpre.2.2.2.1, hpre.2.2.2.2.1⟩
  rw [hpre'.2.2.2.2]; dsimp only [Option.map_some]
  congr 1; unfold closeOneChange
  simp only [hmOwn, hmOpen, Option.isSome_none, Bool.or_false, beq_false_of_ne hne,
    Bool.false_eq_true, ↓reduceIte, hpre'.2.1, hpre'.2.2.1, hp'.2.2.2.2.2.2.2.2.2.2.1,
    hp'.2.2.2.2.2.2.2.2.2.2.2, hidM, hshAny]

/-- **Property 7 / F-27 (`change_eventually_closes`, on reachable states)**:
From ANY reachable state (`Reach {} isNormalNoFake`) where `owner` and `m` (`owner ≠ m`) are
converged on `sh` (online, not forgotten), if `owner` has CLOSED `ch` (`.landed` or `.closed`)
and every landing of `ch` in `sh` has a valid version from `≠ m` with base in `sh`, running
`[syncPull owner, syncComputeMerge owner, syncPush owner false, syncPull m, syncCloseRemote m]`
CLOSES `ch` on `m` with `.landed` iff `changeHasAnyTrunkLiveLanding false s.dag sh ch = true`
(and `.closed` otherwise)! -/
theorem change_eventually_closes {s : State}
    (hr : Reach {} (fun a => a.isNormalNoFake = true) s)
    {owner m : MachineId} {sh : CommitId} {ch : ChangeId}
    {e_ow e_m : ChangeEntry} {reason : CloseReason}
    (hne : owner ≠ m)
    (hrem : s.remote.shared = some sh)
    (howMain : (s.machines owner).main = sh)
    (hmMain : (s.machines m).main = sh)
    (honOw : (s.machines owner).online = true)
    (hfgOw : (s.machines owner).forgotten = false)
    (hnotRemFOw : ∀ sq, findRemoteSheet s.remote.sheets owner ≠ some (.forgotten sq))
    (honM : (s.machines m).online = true)
    (hfgM : (s.machines m).forgotten = false)
    (hnotRemFM : ∀ sq, findRemoteSheet s.remote.sheets m ≠ some (.forgotten sq))
    (hfindOw : findChange (s.machines owner).changes ch = some e_ow)
    (howClosed : e_ow.closed = some reason)
    (hfindM : findChange (s.machines m).changes ch = some e_m)
    (hmOwn : e_m.owner = owner) (hmOpen : e_m.closed = none)
    (hlandVerValid : ∀ c ver, isAncestor s.dag c sh = true → commitLanding s.dag c = some (ch, ver) →
      ∃ vs ow base, commitVersionInfo s.dag ver = some (ch, vs, ow, base) ∧ ow ≠ m ∧ isAncestor s.dag base sh = true) :
    let acts := [.syncPull owner, .syncComputeMerge owner, .syncPush owner false,
                 .syncPull m, .syncCloseRemote m]
    ∃ e', findChange ((run {} s acts).machines m).changes ch = some e' ∧
      e'.closed = some (if changeHasAnyTrunkLiveLanding false s.dag sh ch then .landed else .closed) := by
  have hp := push_pull_installs_sheet hr hne hrem howMain hmMain honOw hfgOw hnotRemFOw honM hfgM hnotRemFM
  have hfb := reach_fullBasicInv hr
  have hcuOw := reach_changesUnique hr owner
  let s4 := run {} s [.syncPull owner, .syncComputeMerge owner, .syncPush owner false, .syncPull m]
  let sheet := buildStatusSheetAt {} s.dag owner
    { (s.machines owner) with sync := { (s.machines owner).sync with lastShared := some sh } }
    ((inspectSelfSheet {} s owner (s.machines owner)).1.sheetSeq + 1)
  have hp' : s4.dag = s.dag ∧ s4.remote.shared = some sh ∧ (s4.machines m).main = sh ∧
      (s4.machines m).changes = (s.machines m).changes ∧ (s4.machines m).knownVersions = (s.machines m).knownVersions ∧
      (s4.machines m).online = true ∧ (s4.machines m).forgotten = false ∧ (s4.machines m).dupMachine = false ∧
      (s4.machines m).sync.lastShared = some sh ∧ sheet.syncedShared = sh ∧
      findRemoteSheet (s4.machines m).seenSheets owner = some (.active sheet) ∧
      findRemoteSheet (s4.machines m).acceptedSheets owner = some (.active sheet) := hp
  have hidM : e_m.id = ch := beq_iff_eq.mp (List.find?_some (p := fun e : ChangeEntry => e.id == ch) hfindM)
  have hshNotOpen : sheet.changes.any (fun p => p.1 == ch) = false := by
    cases h0 : sheet.changes.any (fun p => p.1 == ch)
    · rfl
    · exfalso; rw [List.any_eq_true] at h0; rcases h0 with ⟨p, hpMem, hpId⟩
      dsimp only [sheet] at hpMem; unfold buildStatusSheetAt at hpMem; dsimp only at hpMem
      rw [List.mem_filterMap] at hpMem; rcases hpMem with ⟨e0, he0Mem, he0Res⟩
      split at he0Res
      · rename_i hcond; injection he0Res with heq
        have hid0 : e0.id = ch := by rw [← heq] at hpId; exact beq_iff_eq.mp hpId
        have hfc0 := mem_changes_findChange hcuOw he0Mem
        rw [hid0, hfindOw] at hfc0; injection hfc0 with heq0; subst heq0
        simp [howClosed] at hcond
      · cases he0Res
  have hlandedAnc : (sheet.landed.filter (fun le => le.change == ch)).all
      (fun le => isAncestor s.dag le.landCommit sh) = true := by
    rw [List.all_eq_true]; intro le hleF; rw [List.mem_filter] at hleF
    have hmem := hleF.1; dsimp only [sheet] at hmem; unfold buildStatusSheetAt at hmem; dsimp only at hmem
    rw [List.mem_filterMap] at hmem; rcases hmem with ⟨c, hcR, hcRes⟩
    cases hcl : commitLanding s.dag c with
    | none => rw [hcl] at hcRes; cases hcRes
    | some p =>
      rcases p with ⟨ch0, v0⟩
      rw [hcl] at hcRes; dsimp only at hcRes
      cases hfc : findChange (s.machines owner).changes ch0 with
      | none => rw [hfc] at hcRes; cases hcRes
      | some e0 =>
        rw [hfc] at hcRes; dsimp only at hcRes
        split at hcRes
        · simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte] at hcRes
          injection hcRes with heq; rw [← heq]; dsimp only
          rw [howMain] at hcR; exact (mem_reachSet hfb.dagWf).mp hcR
        · cases hcRes
  have hnoUnseenRev : ((revertsOfChange s.dag sh ch).any fun r => !isAncestor s.dag r sh) = false := by
    cases h0 : (revertsOfChange s.dag sh ch).any (fun r => !isAncestor s.dag r sh)
    · rfl
    · exfalso; rw [List.any_eq_true] at h0; rcases h0 with ⟨r, hrMem, hrNot⟩
      unfold revertsOfChange at hrMem; rw [List.mem_filter] at hrMem
      have hrAnc := (mem_reachSet hfb.dagWf).mp hrMem.1; simp [hrAnc] at hrNot
  change ∃ e', findChange ((doSyncCloseRemote {} s4 m).machines m).changes ch = some e' ∧ _
  unfold doSyncCloseRemote
  simp only [hp'.2.2.2.2.2.2.1, hp'.2.2.2.2.2.2.2.1, hp'.2.2.2.2.2.1, Bool.or_false,
    Bool.false_eq_true, ↓reduceIte, updMachine_same]
  rw [findChange_map_id (fun x => closeOneChange_id {} s4 m _ x)]
  let ms1 := (s4.machines m).acceptedSheets.foldl (fun acc x =>
    if x.1 == m || (findRemoteSheet acc.seenSheets x.1).isNone then acc
    else match x.2 with | .forgotten _ => acc | .active sh0 => receiveLandedFromSheet {} s4.dag m acc sh0 false)
    (s4.machines m)
  have hpre := preReceive_fold_props s4.dag m hmOpen (s4.machines m).acceptedSheets (s4.machines m) (hp'.2.2.2.1.symm ▸ hfindM)
  change ∃ e', Option.map (closeOneChange {} s4 m ms1) (findChange ms1.changes ch) = some e' ∧ _
  have hfc1 : findChange ms1.changes ch = some e_m := hpre.2.2.2.2.1
  have hseen1 : ms1.seenSheets = (s4.machines m).seenSheets := hpre.2.1
  have hacc1 : ms1.acceptedSheets = (s4.machines m).acceptedSheets := hpre.2.2.1
  rw [hfc1]; dsimp only [Option.map_some]
  refine ⟨_, rfl, ?_⟩
  have hms1Kv : ∀ le ∈ sheet.landed, le.change = ch → le.ver ∈ ms1.knownVersions := by
    intro le hleMem hleCh
    have haccMem : (owner, RemoteSheet.active sheet) ∈ (s4.machines m).acceptedSheets := by
      have hf := hp'.2.2.2.2.2.2.2.2.2.2.2
      unfold findRemoteSheet at hf
      have ⟨p, hpFind, hpSnd⟩ := Option.map_eq_some_iff.mp hf
      have hpMem := List.mem_of_find?_eq_some hpFind
      have hpFstB : (p.1 == owner) = true := List.find?_some (p := fun x : MachineId × RemoteSheet => x.1 == owner) hpFind
      have hpFst : p.1 = owner := beq_iff_eq.mp hpFstB
      cases p with | mk k v => dsimp only at hpFst hpSnd; subst hpFst hpSnd; exact hpMem
    have hleInfo : isAncestor s.dag le.landCommit sh = true ∧ commitLanding s.dag le.landCommit = some (ch, le.ver) ∧
        le.ver < s.dag.length := by
      dsimp only [sheet] at hleMem; unfold buildStatusSheetAt at hleMem; dsimp only at hleMem
      rw [List.mem_filterMap] at hleMem; rcases hleMem with ⟨c, hcR, hcRes⟩
      cases hcl : commitLanding s.dag c with
      | none => rw [hcl] at hcRes; cases hcRes
      | some p =>
        rcases p with ⟨ch0, v0⟩
        rw [hcl] at hcRes; dsimp only at hcRes
        cases hfc : findChange (s.machines owner).changes ch0 with
        | none => rw [hfc] at hcRes; cases hcRes
        | some e0 =>
          rw [hfc] at hcRes; dsimp only at hcRes
          split at hcRes
          · rename_i hcond; simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte] at hcRes
            injection hcRes with heq; rw [← heq] at hleCh ⊢; dsimp only at hleCh ⊢
            rw [Bool.and_eq_true] at hcond; rw [howMain] at hcR
            exact ⟨(mem_reachSet hfb.dagWf).mp hcR, hleCh ▸ hcl,
              hfb.knownVerLt owner v0 (List.contains_iff_mem.mp hcond.2)⟩
          · cases hcRes
    have hseenSome : (findRemoteSheet (s4.machines m).seenSheets owner).isSome = true := by
      rw [hp'.2.2.2.2.2.2.2.2.2.2.1]; rfl
    exact hpre.2.2.2.2.2.2 owner sheet le haccMem hne hseenSome hleMem hleCh
      (hp'.1.symm ▸ hleInfo.2.2) (by
        rcases hlandVerValid le.landCommit le.ver hleInfo.1 hleInfo.2.1 with ⟨vs, ow, base, h1, h2, h3⟩
        exact ⟨vs, ow, base, hp'.1.symm ▸ h1, h2, hp'.1.symm ▸ hp'.2.2.1.symm ▸ h3⟩)
  have hnoMissing : ((sheet.landed.filter (fun le => le.change == ch)).any fun le =>
      isCommitLive s.dag sh le.landCommit && !ms1.knownVersions.contains le.ver) = false := by
    cases h0 : (sheet.landed.filter (fun le => le.change == ch)).any (fun le =>
        isCommitLive s.dag sh le.landCommit && !ms1.knownVersions.contains le.ver)
    · rfl
    · exfalso; rw [List.any_eq_true] at h0; rcases h0 with ⟨le, hleF, hcond⟩
      rw [List.mem_filter] at hleF
      have hmem := hms1Kv le hleF.1 (beq_iff_eq.mp hleF.2)
      simp only [List.contains_iff_mem.mpr hmem, Bool.not_true, Bool.and_false, Bool.false_eq_true] at hcond
  have hms1Main : ms1.main = sh := hpre.1.trans hp'.2.2.1
  have hms1Ls : ms1.sync.lastShared = some sh := by
    have hsy : ms1.sync = (s4.machines m).sync := hpre.2.2.2.1
    rw [hsy, hp'.2.2.2.2.2.2.2.2.1]
  unfold closeOneChange
  simp only [hmOwn, hmOpen, Option.isSome_none, Bool.or_false, beq_false_of_ne hne,
    Bool.false_eq_true, ↓reduceIte, hseen1, hacc1, hp'.2.2.2.2.2.2.2.2.2.2.1,
    hp'.2.2.2.2.2.2.2.2.2.2.2, hidM, hshNotOpen, hp'.1, hms1Main, hms1Ls,
    hp'.2.2.2.2.2.2.2.2.2.1, isAncestor_refl, Bool.not_true, hnoUnseenRev, hlandedAnc, hnoMissing]
  split
  · rfl
  · split
    · rename_i hlvAny
      rw [List.any_eq_true] at hlvAny
      rcases hlvAny with ⟨le, hleF, hcond⟩
      rw [List.mem_filter] at hleF
      rw [Bool.and_eq_true, Bool.and_eq_true] at hcond
      have htrunk : changeHasAnyTrunkLiveLanding false s.dag sh ch = true := by
        unfold changeHasAnyTrunkLiveLanding; rw [List.any_eq_true]
        refine ⟨le.landCommit, ?_, ?_⟩
        · unfold isCommitLive at hcond; rw [Bool.and_eq_true] at hcond
          exact (mem_reachSet hfb.dagWf).mpr hcond.1.1.1
        · dsimp only [sheet] at hleF; unfold buildStatusSheetAt at hleF; dsimp only at hleF
          rw [List.mem_filterMap] at hleF
          rcases hleF.1 with ⟨c, _, hcRes⟩
          cases hcl : commitLanding s.dag c with
          | none => rw [hcl] at hcRes; cases hcRes
          | some p =>
            rcases p with ⟨ch0, v0⟩
            rw [hcl] at hcRes; dsimp only at hcRes
            cases hfc : findChange (s.machines owner).changes ch0 with
            | none => rw [hfc] at hcRes; cases hcRes
            | some e0 =>
              rw [hfc] at hcRes; dsimp only at hcRes; split at hcRes
              · simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte] at hcRes
                injection hcRes with heq; rw [← heq] at hleF hcond ⊢; dsimp only at hleF hcond ⊢
                have hp1 : ch0 = ch := beq_iff_eq.mp hleF.2
                rw [hcl, hp1]; simp [hcond.2]
              · cases hcRes
      simp [htrunk]
    · rfl

end Multi
