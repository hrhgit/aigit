import AigitFormal.Multi.Owner

/-!
# Multi-machine protocol: Sheet installation & pre-receive helpers (`OwnerSheet.lean`)

Provides the reachability-backed sheet-installation lemma (`push_pull_installs_sheet`, using
`reach_sheetInv` to guarantee strict `seq` dominance without extra hypotheses) and the
`doSyncCloseRemote` pre-receive lemma (`preReceive_fold_props`) for `OwnerLive.lean`.
-/

namespace Multi

private theorem findRemoteSheet_filter_other :
    ∀ (sheets : List (MachineId × RemoteSheet)) {m owner : MachineId},
      owner ≠ m →
      findRemoteSheet (sheets.filter fun p => p.1 != m) owner = findRemoteSheet sheets owner
  | [], _, _, _ => rfl
  | (k, v) :: rest, m, owner, hne => by
    unfold findRemoteSheet
    simp only [List.filter_cons]
    by_cases hkm : k = m
    · subst hkm
      have hko : (k == owner) = false := beq_false_of_ne hne.symm
      simp only [bne_self_eq_false, Bool.false_eq_true, ↓reduceIte, List.find?_cons, hko]
      exact findRemoteSheet_filter_other rest hne
    · have hkmT : (k != m) = true := bne_iff_ne.mpr hkm
      simp only [hkmT, ↓reduceIte, List.find?_cons]
      by_cases hko : k = owner
      · subst hko; simp
      · have hkoF : (k == owner) = false := beq_false_of_ne hko
        simp only [hkoF]
        exact findRemoteSheet_filter_other rest hne

private theorem foldl_acceptRemoteSheet_other (m owner : MachineId) :
    ∀ (sheets acc : List (MachineId × RemoteSheet)),
      (∀ p ∈ sheets, p.1 ≠ owner) →
      findRemoteSheet (sheets.foldl (fun a p => if p.1 == m then a else acceptRemoteSheet {} a p.1 p.2) acc) owner =
      findRemoteSheet acc owner
  | [], _, _ => rfl
  | (k, v) :: rest, acc, hne => by
    simp only [List.foldl_cons]
    have hko : k ≠ owner := hne (k, v) (List.Mem.head _)
    rw [foldl_acceptRemoteSheet_other m owner rest _ (fun p hp => hne p (List.Mem.tail _ hp))]
    split
    · rfl
    · unfold acceptRemoteSheet; simp only [Bool.false_eq_true, ↓reduceIte]
      cases findRemoteSheet acc k with
      | none => exact findRemoteSheet_upsert_other acc v hko.symm
      | some cur =>
        dsimp only; split
        · exact findRemoteSheet_upsert_other acc v hko.symm
        · rfl

private theorem foldl_acceptRemoteSheet_of_unique (m owner : MachineId) (rs : RemoteSheet) :
    ∀ (sheets acc : List (MachineId × RemoteSheet)),
      List.Pairwise (fun a b => a.1 ≠ b.1) sheets →
      (owner, rs) ∈ sheets →
      owner ≠ m →
      (∀ cur, findRemoteSheet acc owner = some cur → cur.seq < rs.seq) →
      findRemoteSheet (sheets.foldl (fun a p => if p.1 == m then a else acceptRemoteSheet {} a p.1 p.2) acc) owner =
      some rs
  | [], _, _, hmem, _, _ => by cases hmem
  | (k, v) :: rest, acc, hpw, hmem, hne, hlt => by
    rw [List.pairwise_cons] at hpw
    simp only [List.foldl_cons, List.mem_cons] at hmem ⊢
    rcases hmem with hhead | htail
    · injection hhead with hk hv; subst hk hv
      have hneB : (owner == m) = false := beq_false_of_ne hne
      simp only [hneB, Bool.false_eq_true, ↓reduceIte]
      rw [foldl_acceptRemoteSheet_other m owner rest _ (fun p hp => (hpw.1 p hp).symm)]
      unfold acceptRemoteSheet; simp only [Bool.false_eq_true, ↓reduceIte]
      cases hc : findRemoteSheet acc owner with
      | none => exact findRemoteSheet_upsert_same acc owner rs
      | some cur =>
        dsimp only; have hlt' := hlt cur hc
        simp only [hlt', ↓reduceIte]
        exact findRemoteSheet_upsert_same acc owner rs
    · have hko : k ≠ owner := hpw.1 (owner, rs) htail
      have hpres : findRemoteSheet (if (k == m) = true then acc else acceptRemoteSheet {} acc k v) owner =
          findRemoteSheet acc owner := by
        split
        · rfl
        · unfold acceptRemoteSheet; simp only [Bool.false_eq_true, ↓reduceIte]
          cases findRemoteSheet acc k with
          | none => exact findRemoteSheet_upsert_other acc v hko.symm
          | some cur =>
            dsimp only; split
            · exact findRemoteSheet_upsert_other acc v hko.symm
            · rfl
      exact foldl_acceptRemoteSheet_of_unique m owner rs rest _ hpw.2 htail hne (fun cur hc => by
        rw [hpres] at hc; exact hlt cur hc)

private theorem inspectSelfSheet_reach_ok {s : State} (hsi : SheetInv s) {m : MachineId}
    (hnotRemF : ∀ sq, findRemoteSheet s.remote.sheets m ≠ some (.forgotten sq)) :
    (inspectSelfSheet {} s m (s.machines m)).2 = true ∧
    (inspectSelfSheet {} s m (s.machines m)).1.main = (s.machines m).main ∧
    (inspectSelfSheet {} s m (s.machines m)).1.changes = (s.machines m).changes ∧
    (inspectSelfSheet {} s m (s.machines m)).1.knownVersions = (s.machines m).knownVersions ∧
    (inspectSelfSheet {} s m (s.machines m)).1.online = (s.machines m).online ∧
    (inspectSelfSheet {} s m (s.machines m)).1.forgotten = (s.machines m).forgotten ∧
    (inspectSelfSheet {} s m (s.machines m)).1.dupMachine = false ∧
    (inspectSelfSheet {} s m (s.machines m)).1.selfSheetSeen = findRemoteSheet s.remote.sheets m ∧
    (inspectSelfSheet {} s m (s.machines m)).1.acceptedSheets = (s.machines m).acceptedSheets ∧
    (∀ rRem, findRemoteSheet s.remote.sheets m = some rRem →
      rRem.seq ≤ (inspectSelfSheet {} s m (s.machines m)).1.sheetSeq) := by
  unfold inspectSelfSheet
  cases hr : findRemoteSheet s.remote.sheets m with
  | none =>
    simp [hsi.noDup m]
  | some rs =>
    cases rs with
    | forgotten sq => exact absurd hr (hnotRemF sq)
    | active sh =>
      have hsite : sh.site = (s.machines m).site := (hsi.remoteSite m sh hr).trans (hsi.siteEq m).symm
      simp only [hsite, bne_self_eq_false, Bool.and_false, Bool.false_eq_true, ↓reduceIte, hsi.noDup m]
      refine ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, fun rRem hrr => ?_⟩
      injection hrr with heq; subst heq; exact Nat.le_max_right _ _

/-- From any reachable state (`Act.isNormalNoFake`) where `owner` and `m` are both converged on
`sh`, running `[syncPull owner, syncComputeMerge owner, syncPush owner false, syncPull m]`
installs `owner`'s fresh status sheet (with `syncedShared = sh`) into BOTH `m.seenSheets` and
`m.acceptedSheets` while leaving `dag`, `remote.shared`, and `m`'s center state untouched. -/
theorem push_pull_installs_sheet {s : State}
    (hr : Reach {} (fun a => a.isNormalNoFake = true) s)
    {owner m : MachineId} {sh : CommitId}
    (hne : owner ≠ m)
    (hrem : s.remote.shared = some sh)
    (howMain : (s.machines owner).main = sh)
    (hmMain : (s.machines m).main = sh)
    (honOw : (s.machines owner).online = true)
    (hfgOw : (s.machines owner).forgotten = false)
    (hnotRemFOw : ∀ sq, findRemoteSheet s.remote.sheets owner ≠ some (.forgotten sq))
    (honM : (s.machines m).online = true)
    (hfgM : (s.machines m).forgotten = false)
    (hnotRemFM : ∀ sq, findRemoteSheet s.remote.sheets m ≠ some (.forgotten sq)) :
    let s4 := run {} s [.syncPull owner, .syncComputeMerge owner, .syncPush owner false, .syncPull m]
    let sheet := buildStatusSheetAt {} s.dag owner
      { (s.machines owner) with sync := { (s.machines owner).sync with lastShared := some sh } }
      ((inspectSelfSheet {} s owner (s.machines owner)).1.sheetSeq + 1)
    s4.dag = s.dag ∧
    s4.remote.shared = some sh ∧
    (s4.machines m).main = sh ∧
    (s4.machines m).changes = (s.machines m).changes ∧
    (s4.machines m).knownVersions = (s.machines m).knownVersions ∧
    (s4.machines m).online = true ∧
    (s4.machines m).forgotten = false ∧
    (s4.machines m).dupMachine = false ∧
    (s4.machines m).sync.lastShared = some sh ∧
    sheet.syncedShared = sh ∧
    findRemoteSheet (s4.machines m).seenSheets owner = some (.active sheet) ∧
    findRemoteSheet (s4.machines m).acceptedSheets owner = some (.active sheet) := by
  have hsi := reach_sheetInv hr
  have hfb := reach_fullBasicInv hr
  let s1 := doSyncPull {} s owner
  let s2 := doSyncComputeMerge {} s1 owner
  let s3 := doSyncPush {} s2 owner false
  let s4 := doSyncPull {} s3 m
  have hinOw := inspectSelfSheet_reach_ok hsi hnotRemFOw
  have hgoOw : (!(s.machines owner).online || (s.machines owner).forgotten || (s.machines owner).dupMachine) = false := by
    simp [honOw, hfgOw, hsi.noDup owner]
  have hs1Dag : s1.dag = s.dag := by
    dsimp only [s1]; unfold doSyncPull; simp only [hgoOw, Bool.false_eq_true, ↓reduceIte, hinOw.1, Bool.not_true]
  have hs1Rem : s1.remote = s.remote := by
    dsimp only [s1]; unfold doSyncPull; simp only [hgoOw, Bool.false_eq_true, ↓reduceIte, hinOw.1, Bool.not_true]
  have hs1M : s1.machines m = s.machines m := by
    dsimp only [s1]; unfold doSyncPull
    simp only [hgoOw, Bool.false_eq_true, ↓reduceIte, hinOw.1, Bool.not_true, updMachine_other hne.symm]
  have hs1Ow : (s1.machines owner).main = sh ∧ (s1.machines owner).changes = (s.machines owner).changes ∧
      (s1.machines owner).knownVersions = (s.machines owner).knownVersions ∧
      (s1.machines owner).online = true ∧ (s1.machines owner).forgotten = false ∧
      (s1.machines owner).dupMachine = false ∧ (s1.machines owner).sync.lastShared = some sh ∧
      (s1.machines owner).selfSheetSeen = findRemoteSheet s.remote.sheets owner ∧
      (s1.machines owner).sheetSeq = (inspectSelfSheet {} s owner (s.machines owner)).1.sheetSeq := by
    dsimp only [s1]; unfold doSyncPull
    simp only [hgoOw, Bool.false_eq_true, ↓reduceIte, hinOw.1, Bool.not_true, updMachine_same]
    refine ⟨hinOw.2.1.trans howMain, hinOw.2.2.1, hinOw.2.2.2.1,
      hinOw.2.2.2.2.1.trans honOw, hinOw.2.2.2.2.2.1.trans hfgOw,
      hinOw.2.2.2.2.2.2.1, hrem, hinOw.2.2.2.2.2.2.2.1, trivial⟩
  have hs2Dag : s2.dag = s.dag := by
    dsimp only [s2]; unfold doSyncComputeMerge
    simp only [hs1Ow.2.2.2.2.1, hs1Ow.2.2.2.2.2.1, hs1Ow.2.2.2.2.2.2.1, hs1Ow.1,
      Bool.or_false, beq_self_eq_true, Bool.false_eq_true, ↓reduceIte, hs1Dag]
  have hs2Rem : s2.remote = s.remote := by
    dsimp only [s2]; unfold doSyncComputeMerge
    simp only [hs1Ow.2.2.2.2.1, hs1Ow.2.2.2.2.2.1, hs1Ow.2.2.2.2.2.2.1, hs1Ow.1,
      Bool.or_false, beq_self_eq_true, Bool.false_eq_true, ↓reduceIte, hs1Rem]
  have hs2M : s2.machines m = s.machines m := by
    dsimp only [s2]; unfold doSyncComputeMerge
    simp only [hs1Ow.2.2.2.2.1, hs1Ow.2.2.2.2.2.1, hs1Ow.2.2.2.2.2.2.1, hs1Ow.1,
      Bool.or_false, beq_self_eq_true, Bool.false_eq_true, ↓reduceIte, updMachine_other hne.symm, hs1M]
  have hs2Ow : (s2.machines owner).main = sh ∧ (s2.machines owner).changes = (s.machines owner).changes ∧
      (s2.machines owner).knownVersions = (s.machines owner).knownVersions ∧
      (s2.machines owner).online = true ∧ (s2.machines owner).forgotten = false ∧
      (s2.machines owner).dupMachine = false ∧ (s2.machines owner).sync.lastShared = some sh ∧
      (s2.machines owner).sync.pendingMerge = none ∧
      (s2.machines owner).selfSheetSeen = findRemoteSheet s.remote.sheets owner ∧
      (s2.machines owner).sheetSeq = (inspectSelfSheet {} s owner (s.machines owner)).1.sheetSeq := by
    dsimp only [s2]; unfold doSyncComputeMerge
    simp only [hs1Ow.1, hs1Ow.2.1, hs1Ow.2.2.1, hs1Ow.2.2.2.1, hs1Ow.2.2.2.2.1, hs1Ow.2.2.2.2.2.1,
      hs1Ow.2.2.2.2.2.2.1, hs1Ow.2.2.2.2.2.2.2.1, hs1Ow.2.2.2.2.2.2.2.2,
      Bool.or_false, beq_self_eq_true, Bool.false_eq_true, ↓reduceIte, updMachine_same]
    exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
  have hsi2 : SheetInv s2 :=
    step_sheetInv (step_sheetInv hsi (a := .syncPull owner) rfl) (a := .syncComputeMerge owner) rfl
  have hnotRemF2 : ∀ sq, findRemoteSheet s2.remote.sheets owner ≠ some (.forgotten sq) := by
    rw [hs2Rem]; exact hnotRemFOw
  have hin2 := inspectSelfSheet_reach_ok hsi2 hnotRemF2
  have hgo2 : (!(s2.machines owner).online || (s2.machines owner).forgotten || (s2.machines owner).dupMachine) = false := by
    simp [hs2Ow.2.2.2.1, hs2Ow.2.2.2.2.1, hs2Ow.2.2.2.2.2.1]
  have hptNone : pushTargetOf s2 owner = none := by
    unfold pushTargetOf
    simp [hs2Ow.2.2.2.2.2.2.2.1, hs2Ow.2.2.2.2.2.2.1, hs2Ow.1]
  have hcas2 : (findRemoteSheet s2.remote.sheets owner == (s2.machines owner).selfSheetSeen) = true := by
    rw [hs2Rem, hs2Ow.2.2.2.2.2.2.2.2.1, beq_self_eq_true]
  have hseq2 : (inspectSelfSheet {} s2 owner (s2.machines owner)).1.sheetSeq =
      (inspectSelfSheet {} s owner (s.machines owner)).1.sheetSeq := by
    cases hf : findRemoteSheet s.remote.sheets owner with
    | none =>
      have h0 := hs2Ow.2.2.2.2.2.2.2.2.2
      unfold inspectSelfSheet at h0 ⊢
      rw [hs2Rem, hf]; rw [hf] at h0; exact h0
    | some rs =>
      cases rs with
      | forgotten sq => exact absurd hf (hnotRemFOw sq)
      | active sh0 =>
        have hst : sh0.site = owner := hsi.remoteSite owner sh0 hf
        have h0 := hs2Ow.2.2.2.2.2.2.2.2.2
        unfold inspectSelfSheet at h0 ⊢
        rw [hs2Rem, hf]; dsimp only
        rw [hf] at h0; dsimp only at h0
        rw [hst, hsi2.siteEq owner, hsi.siteEq owner]
        rw [hst, hsi.siteEq owner] at h0
        simp only [bne_self_eq_false, Bool.and_false, Bool.false_eq_true, ↓reduceIte] at h0 ⊢
        rw [h0]; exact Nat.max_eq_left (Nat.le_max_right _ _)
  let seqNew := (inspectSelfSheet {} s owner (s.machines owner)).1.sheetSeq + 1
  let sheet := buildStatusSheetAt {} s.dag owner
    { (s.machines owner) with sync := { (s.machines owner).sync with lastShared := some sh } } seqNew
  have hsheetEq : buildStatusSheetAt {} s2.dag owner
      { (inspectSelfSheet {} s2 owner (s2.machines owner)).1 with
        sync := { (s2.machines owner).sync with lastShared := (s2.machines owner).sync.lastShared, pendingMerge := none } }
      ((inspectSelfSheet {} s2 owner (s2.machines owner)).1.sheetSeq + 1) = sheet := by
    have hsite2 : (inspectSelfSheet {} s2 owner (s2.machines owner)).1.site = (s.machines owner).site := by
      have : (inspectSelfSheet {} s2 owner (s2.machines owner)).1.site = (s2.machines owner).site := by
        unfold inspectSelfSheet; cases findRemoteSheet s2.remote.sheets owner with
        | none => rfl | some rs => cases rs with | forgotten _ => rfl | active _ => dsimp only; split <;> rfl
      rw [this, hsi2.siteEq owner, hsi.siteEq owner]
    have hmEq : (inspectSelfSheet {} s2 owner (s2.machines owner)).1.main = (s.machines owner).main :=
      hin2.2.1.trans (hs2Ow.1.trans howMain.symm)
    have hchEq : (inspectSelfSheet {} s2 owner (s2.machines owner)).1.changes = (s.machines owner).changes :=
      hin2.2.2.1.trans hs2Ow.2.1
    have hkvEq : (inspectSelfSheet {} s2 owner (s2.machines owner)).1.knownVersions = (s.machines owner).knownVersions :=
      hin2.2.2.2.1.trans hs2Ow.2.2.1
    dsimp only [sheet, seqNew]; unfold buildStatusSheetAt
    simp only [hs2Dag, hmEq, hchEq, hkvEq, hs2Ow.2.2.2.2.2.2.1, hsite2, hseq2]
  have hs3Dag : s3.dag = s.dag := by
    dsimp only [s3]; unfold doSyncPush
    simp only [hgo2, Bool.false_eq_true, ↓reduceIte, hin2.1, Bool.not_true, Bool.false_or, hcas2, hs2Dag]
  have hs3Sh : s3.remote.shared = some sh := by
    dsimp only [s3]; unfold doSyncPush
    simp only [hgo2, Bool.false_eq_true, ↓reduceIte, hin2.1, Bool.not_true, Bool.false_or, hcas2]
    rw [hptNone, hs2Rem]; exact hrem
  have hs3Sheets : s3.remote.sheets = upsertRemoteSheet s.remote.sheets owner (.active sheet) := by
    dsimp only [s3]; unfold doSyncPush
    simp only [hgo2, Bool.false_eq_true, ↓reduceIte, hin2.1, Bool.not_true, Bool.false_or, hcas2]
    rw [hptNone, hsheetEq, hs2Rem]
  have hs3M : s3.machines m = s.machines m := by
    dsimp only [s3]; unfold doSyncPush
    simp only [hgo2, Bool.false_eq_true, ↓reduceIte, hin2.1, Bool.not_true, Bool.false_or, hcas2,
      updMachine_other hne.symm, hs2M]
  have hsi3 : SheetInv s3 := step_sheetInv hsi2 (a := .syncPush owner false) rfl
  have hnotRemF3 : ∀ sq, findRemoteSheet s3.remote.sheets m ≠ some (.forgotten sq) := by
    rw [hs3Sheets, findRemoteSheet_upsert_other s.remote.sheets _ hne.symm]; exact hnotRemFM
  have hin3 := inspectSelfSheet_reach_ok hsi3 hnotRemF3
  have hgo3 : (!(s3.machines m).online || (s3.machines m).forgotten || (s3.machines m).dupMachine) = false := by
    rw [hs3M]; simp [honM, hfgM, hsi.noDup m]
  have hsyncSh : sheet.syncedShared = sh := by
    dsimp only [sheet]; unfold buildStatusSheetAt; dsimp only
    rw [howMain]; exact mergeBase_eq_left_of_anc hfb.dagWf (isAncestor_refl s.dag sh)
  have hseenOw : findRemoteSheet (s4.machines m).seenSheets owner = some (.active sheet) := by
    dsimp only [s4]; unfold doSyncPull
    simp only [hgo3, Bool.false_eq_true, ↓reduceIte, hin3.1, Bool.not_true, updMachine_same, hs3Sheets]
    rw [findRemoteSheet_filter_other _ hne]
    exact findRemoteSheet_upsert_same s.remote.sheets owner (.active sheet)
  have haccOw : findRemoteSheet (s4.machines m).acceptedSheets owner = some (.active sheet) := by
    dsimp only [s4]; unfold doSyncPull
    simp only [hgo3, Bool.false_eq_true, ↓reduceIte, hin3.1, Bool.not_true, updMachine_same]
    rw [hin3.2.2.2.2.2.2.2.2.1, hs3M]
    have hmemS3 : (owner, RemoteSheet.active sheet) ∈ s3.remote.sheets := by
      have hfind : findRemoteSheet s3.remote.sheets owner = some (.active sheet) := by
        rw [hs3Sheets]; exact findRemoteSheet_upsert_same s.remote.sheets owner (.active sheet)
      unfold findRemoteSheet at hfind
      have ⟨p, hpFind, hpSnd⟩ := Option.map_eq_some_iff.mp hfind
      have hpMem := List.mem_of_find?_eq_some hpFind
      have hpFstB : (p.1 == owner) = true := List.find?_some (p := fun x : MachineId × RemoteSheet => x.1 == owner) hpFind
      have hpFst : p.1 = owner := beq_iff_eq.mp hpFstB
      cases p with | mk k v => dsimp only at hpFst hpSnd; subst hpFst hpSnd; exact hpMem
    refine foldl_acceptRemoteSheet_of_unique m owner (.active sheet) s3.remote.sheets
      (s.machines m).acceptedSheets hsi3.remoteUnique hmemS3 hne (fun cur hcur => ?_)
    have ⟨rRem, hrRem, hle⟩ := hsi.acceptedSeqLe m owner cur hcur
    have hle2 := hinOw.2.2.2.2.2.2.2.2.2 rRem hrRem
    change cur.seq < seqNew
    dsimp only [seqNew]
    omega
  change s4.dag = s.dag ∧ s4.remote.shared = some sh ∧ (s4.machines m).main = sh ∧
    (s4.machines m).changes = (s.machines m).changes ∧ (s4.machines m).knownVersions = (s.machines m).knownVersions ∧
    (s4.machines m).online = true ∧ (s4.machines m).forgotten = false ∧ (s4.machines m).dupMachine = false ∧
    (s4.machines m).sync.lastShared = some sh ∧ sheet.syncedShared = sh ∧
    findRemoteSheet (s4.machines m).seenSheets owner = some (.active sheet) ∧
    findRemoteSheet (s4.machines m).acceptedSheets owner = some (.active sheet)
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, hsyncSh, hseenOw, haccOw⟩
  · dsimp only [s4]; unfold doSyncPull; simp only [hgo3, Bool.false_eq_true, ↓reduceIte, hin3.1, Bool.not_true, hs3Dag]
  · dsimp only [s4]; unfold doSyncPull; simp only [hgo3, Bool.false_eq_true, ↓reduceIte, hin3.1, Bool.not_true, hs3Sh]
  · dsimp only [s4]; unfold doSyncPull
    simp only [hgo3, Bool.false_eq_true, ↓reduceIte, hin3.1, Bool.not_true, updMachine_same]
    exact hin3.2.1.trans (by rw [hs3M]; exact hmMain)
  · dsimp only [s4]; unfold doSyncPull
    simp only [hgo3, Bool.false_eq_true, ↓reduceIte, hin3.1, Bool.not_true, updMachine_same]
    exact hin3.2.2.1.trans (by rw [hs3M])
  · dsimp only [s4]; unfold doSyncPull
    simp only [hgo3, Bool.false_eq_true, ↓reduceIte, hin3.1, Bool.not_true, updMachine_same]
    exact hin3.2.2.2.1.trans (by rw [hs3M])
  · dsimp only [s4]; unfold doSyncPull
    simp only [hgo3, Bool.false_eq_true, ↓reduceIte, hin3.1, Bool.not_true, updMachine_same]
    exact hin3.2.2.2.2.1.trans (by rw [hs3M]; exact honM)
  · dsimp only [s4]; unfold doSyncPull
    simp only [hgo3, Bool.false_eq_true, ↓reduceIte, hin3.1, Bool.not_true, updMachine_same]
    exact hin3.2.2.2.2.2.1.trans (by rw [hs3M]; exact hfgM)
  · dsimp only [s4]; unfold doSyncPull
    simp only [hgo3, Bool.false_eq_true, ↓reduceIte, hin3.1, Bool.not_true, updMachine_same]
    exact hin3.2.2.2.2.2.2.1
  · dsimp only [s4]; unfold doSyncPull
    simp only [hgo3, Bool.false_eq_true, ↓reduceIte, hin3.1, Bool.not_true, updMachine_same, hs3Sh]

/-! ## Helpers for `doSyncCloseRemote` pre-receive and `findChange` -/

theorem findChange_map_id {cs : List ChangeEntry} {f : ChangeEntry → ChangeEntry}
    (hfid : ∀ x, (f x).id = x.id) (ch : ChangeId) :
    findChange (cs.map f) ch = (findChange cs ch).map f := by
  unfold findChange; induction cs with
  | nil => rfl
  | cons x rest ih =>
    simp only [List.map_cons, List.find?_cons, hfid x]
    cases (x.id == ch) <;> simp [ih]

private theorem reconcile_preserves_open_findChange (d : Dag) (ms : MachineState)
    {ch : ChangeId} {e : ChangeEntry}
    (hfc : findChange ms.changes ch = some e) (hopen : e.closed = none) :
    findChange (reconcileChangesOnMain {} d ms).changes ch = some e := by
  unfold reconcileChangesOnMain; dsimp only
  rw [findChange_map_id (fun x => by
    cases x.closed with
    | none => rfl
    | some r => cases r with | closed => rfl | landed => dsimp only; split <;> (split <;> rfl))]
  rw [hfc]; simp [hopen]

private theorem receiveOneVersion_fromLanding_meta (d : Dag) (m : MachineId) (ms : MachineState)
    (ver : CommitId) {ch : ChangeId} {e : ChangeEntry}
    (hfc : findChange ms.changes ch = some e) (hopen : e.closed = none) :
    let ms' := receiveOneVersion {} d m ms ver true
    ms'.main = ms.main ∧
    ms'.seenSheets = ms.seenSheets ∧
    ms'.acceptedSheets = ms.acceptedSheets ∧
    ms'.sync = ms.sync ∧
    findChange ms'.changes ch = some e ∧
    (∀ v ∈ ms.knownVersions, v ∈ ms'.knownVersions) := by
  have hupSame : ∀ (cs : List ChangeEntry) (entry : ChangeEntry),
      findChange cs ch = some e → entry.id ≠ ch → findChange (upsertChange cs entry) ch = some e := by
    intro cs entry; induction cs with
    | nil => intro h _; cases h
    | cons x rest ih =>
      intro hf hne; unfold upsertChange
      by_cases hxe : x.id = entry.id
      · have hxT : (x.id == entry.id) = true := beq_iff_eq.mpr hxe
        simp only [hxT, ↓reduceIte, findChange, List.find?_cons] at hf ⊢
        have hxF : (x.id == ch) = false := beq_false_of_ne (hxe.symm ▸ hne)
        have heF : (entry.id == ch) = false := beq_false_of_ne hne
        rw [hxF] at hf; rw [heF]; exact hf
      · have hxF : (x.id == entry.id) = false := beq_false_of_ne hxe
        simp only [hxF, Bool.false_eq_true, ↓reduceIte, findChange, List.find?_cons] at hf ⊢
        cases hxc : (x.id == ch) with
        | true => rw [hxc] at hf; exact hf
        | false => rw [hxc] at hf; exact ih hf hne
  unfold receiveOneVersion; dsimp only
  cases commitVersionInfo d ver with
  | none => exact ⟨rfl, rfl, rfl, rfl, hfc, (fun _ h => h)⟩
  | some info =>
    dsimp only; split
    · exact ⟨rfl, rfl, rfl, rfl, hfc, (fun _ h => h)⟩
    · cases hfi : findChange ms.changes info.1 with
      | some e0 =>
        dsimp only; split
        · exact ⟨rfl, rfl, rfl, rfl, hfc, (fun _ h => h)⟩
        · simp only [↓reduceIte]; split
          · exact ⟨rfl, rfl, rfl, rfl, hfc, (fun _ h => h)⟩
          · exact ⟨rfl, rfl, rfl, rfl, reconcile_preserves_open_findChange d _ hfc hopen,
              (fun v hv => by unfold reconcileChangesOnMain appendUnique; dsimp only; split; exact hv; exact List.mem_append_left _ hv)⟩
      | none =>
        have hne : info.1 ≠ ch := fun heq => by rw [heq, hfc] at hfi; cases hfi
        exact ⟨rfl, rfl, rfl, rfl,
          reconcile_preserves_open_findChange d _ (hupSame ms.changes _ hfc hne) hopen,
          (fun v hv => by unfold reconcileChangesOnMain appendUnique; dsimp only; split; exact hv; exact List.mem_append_left _ hv)⟩

private theorem receiveOneVersion_fromLanding_adds_ver (d : Dag) (m : MachineId) (ms : MachineState)
    {ver : CommitId} {ch : ChangeId} {vs : Nat} {ow base : CommitId} {e : ChangeEntry}
    (hvi : commitVersionInfo d ver = some (ch, vs, ow, base))
    (howNe : ow ≠ m) (hbase : isAncestor d base ms.main = true)
    (hfc : findChange ms.changes ch = some e) (hopen : e.closed = none) :
    ver ∈ (receiveOneVersion {} d m ms ver true).knownVersions := by
  unfold receiveOneVersion
  simp only [hvi, beq_false_of_ne howNe, hbase, Bool.not_true, Bool.or_false,
    Bool.false_eq_true, ↓reduceIte, hfc, hopen, Option.isSome_none]
  cases hc : ms.knownVersions.contains ver with
  | true => simp only [↓reduceIte]; exact List.contains_iff_mem.mp hc
  | false =>
    simp only [Bool.false_eq_true, ↓reduceIte]
    unfold reconcileChangesOnMain appendUnique; simp only [hc, Bool.false_eq_true, ↓reduceIte, List.mem_append, List.mem_singleton, or_true]

theorem preReceive_fold_props (d : Dag) (m : MachineId) {ch : ChangeId} {e : ChangeEntry}
    (hopen : e.closed = none) :
    ∀ (ps : List (MachineId × RemoteSheet)) (ms : MachineState),
      findChange ms.changes ch = some e →
      let ms' := ps.foldl (fun acc x =>
        if x.1 == m || (findRemoteSheet acc.seenSheets x.1).isNone then acc
        else match x.2 with | .forgotten _ => acc | .active sheet => receiveLandedFromSheet {} d m acc sheet false) ms
      ms'.main = ms.main ∧ ms'.seenSheets = ms.seenSheets ∧
      ms'.acceptedSheets = ms.acceptedSheets ∧ ms'.sync = ms.sync ∧
      findChange ms'.changes ch = some e ∧
      (∀ v ∈ ms.knownVersions, v ∈ ms'.knownVersions) ∧
      (∀ other sheet le, (other, RemoteSheet.active sheet) ∈ ps → other ≠ m →
        (findRemoteSheet ms.seenSheets other).isSome = true →
        le ∈ sheet.landed → le.change = ch → le.ver < d.length →
        (∃ vs ow base, commitVersionInfo d le.ver = some (ch, vs, ow, base) ∧ ow ≠ m ∧ isAncestor d base ms.main = true) →
        le.ver ∈ ms'.knownVersions) := by
  have hland : ∀ (les : List LandedSheetEntry) (ms : MachineState),
      findChange ms.changes ch = some e →
      let ms' := les.foldl (fun acc le =>
        if decide (le.ver < d.length) && !acc.knownVersions.contains le.ver then
          if (match findChange acc.changes le.change with | some e0 => e0.closed.isNone | none => false) then
            receiveOneVersion {} d m acc le.ver true else acc else acc) ms
      ms'.main = ms.main ∧ ms'.seenSheets = ms.seenSheets ∧
      ms'.acceptedSheets = ms.acceptedSheets ∧ ms'.sync = ms.sync ∧
      findChange ms'.changes ch = some e ∧
      (∀ v ∈ ms.knownVersions, v ∈ ms'.knownVersions) ∧
      (∀ le ∈ les, le.change = ch → le.ver < d.length →
        (∃ vs ow base, commitVersionInfo d le.ver = some (ch, vs, ow, base) ∧ ow ≠ m ∧ isAncestor d base ms.main = true) →
        le.ver ∈ ms'.knownVersions) := by
    intro les; induction les with
    | nil => intro ms hfc; exact ⟨rfl, rfl, rfl, rfl, hfc, (fun _ h => h), (fun _ h => by cases h)⟩
    | cons le rest ih =>
      intro ms hfc; simp only [List.foldl_cons]
      have hst : let acc1 := if decide (le.ver < d.length) && !ms.knownVersions.contains le.ver then
            if (match findChange ms.changes le.change with | some e0 => e0.closed.isNone | none => false) then
              receiveOneVersion {} d m ms le.ver true else ms else ms
          acc1.main = ms.main ∧ acc1.seenSheets = ms.seenSheets ∧
          acc1.acceptedSheets = ms.acceptedSheets ∧ acc1.sync = ms.sync ∧
          findChange acc1.changes ch = some e ∧ (∀ v ∈ ms.knownVersions, v ∈ acc1.knownVersions) ∧
          (le.change = ch → le.ver < d.length →
            (∃ vs ow base, commitVersionInfo d le.ver = some (ch, vs, ow, base) ∧ ow ≠ m ∧ isAncestor d base ms.main = true) →
            le.ver ∈ acc1.knownVersions) := by
        dsimp only
        cases hlt : decide (le.ver < d.length) with
        | false =>
          simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
          exact ⟨trivial, trivial, trivial, trivial, hfc, (fun _ h => h), (fun _ hlv _ => absurd (decide_eq_true hlv) (by rw [hlt]; decide))⟩
        | true =>
          cases hkv : ms.knownVersions.contains le.ver with
          | true =>
            simp only [Bool.not_true, Bool.and_false, Bool.false_eq_true, ↓reduceIte]
            exact ⟨trivial, trivial, trivial, trivial, hfc, (fun _ h => h), (fun _ _ _ => List.contains_iff_mem.mp hkv)⟩
          | false =>
            simp only [Bool.not_false, Bool.and_true, ↓reduceIte]
            cases hfl : findChange ms.changes le.change with
            | none =>
              dsimp only
              exact ⟨rfl, rfl, rfl, rfl, hfc, (fun _ h => h), (fun hch _ _ => by rw [hch, hfc] at hfl; cases hfl)⟩
            | some e0 =>
              dsimp only
              by_cases ho0 : e0.closed.isNone = true
              · simp only [ho0, ↓reduceIte]
                have hm := receiveOneVersion_fromLanding_meta d m ms le.ver hfc hopen
                exact ⟨hm.1, hm.2.1, hm.2.2.1, hm.2.2.2.1, hm.2.2.2.2.1, hm.2.2.2.2.2,
                  (fun _ _ ⟨vs, ow, base, hvi, howNe, hbase⟩ =>
                    receiveOneVersion_fromLanding_adds_ver d m ms hvi howNe hbase hfc hopen)⟩
              · split
                · rename_i h1; exact absurd h1 ho0
                · exact ⟨rfl, rfl, rfl, rfl, hfc, (fun _ h => h), (fun hch _ _ => by
                    rw [hch, hfc] at hfl; injection hfl with heq; subst heq; simp [hopen] at ho0)⟩
      have hr := ih _ hst.2.2.2.2.1
      refine ⟨hr.1.trans hst.1, hr.2.1.trans hst.2.1, hr.2.2.1.trans hst.2.2.1, hr.2.2.2.1.trans hst.2.2.2.1,
        hr.2.2.2.2.1, (fun v hv => hr.2.2.2.2.2.1 v (hst.2.2.2.2.2.1 v hv)), (fun le0 hmem hch hlt hvi => ?_)⟩
      simp only [List.mem_cons] at hmem
      rcases hmem with rfl | htail
      · exact hr.2.2.2.2.2.1 _ (hst.2.2.2.2.2.2 hch hlt hvi)
      · exact hr.2.2.2.2.2.2 le0 htail hch hlt (by rcases hvi with ⟨vs, ow, base, h1, h2, h3⟩; exact ⟨vs, ow, base, h1, h2, hst.1 ▸ h3⟩)
  intro ps; induction ps with
  | nil => intro ms hfc; exact ⟨rfl, rfl, rfl, rfl, hfc, (fun _ h => h), (fun _ _ _ h => by cases h)⟩
  | cons p rest ih =>
    intro ms hfc; simp only [List.foldl_cons]
    have hst : let acc1 := if p.1 == m || (findRemoteSheet ms.seenSheets p.1).isNone then ms
          else match p.2 with | .forgotten _ => ms | .active sheet => receiveLandedFromSheet {} d m ms sheet false
        acc1.main = ms.main ∧ acc1.seenSheets = ms.seenSheets ∧
        acc1.acceptedSheets = ms.acceptedSheets ∧ acc1.sync = ms.sync ∧
        findChange acc1.changes ch = some e ∧ (∀ v ∈ ms.knownVersions, v ∈ acc1.knownVersions) ∧
        (∀ sheet le, p = (p.1, RemoteSheet.active sheet) → p.1 ≠ m →
          (findRemoteSheet ms.seenSheets p.1).isSome = true →
          le ∈ sheet.landed → le.change = ch → le.ver < d.length →
          (∃ vs ow base, commitVersionInfo d le.ver = some (ch, vs, ow, base) ∧ ow ≠ m ∧ isAncestor d base ms.main = true) →
          le.ver ∈ acc1.knownVersions) := by
      dsimp only
      cases hg : (p.1 == m || (findRemoteSheet ms.seenSheets p.1).isNone) with
      | true =>
        simp only [↓reduceIte]
        exact ⟨trivial, trivial, trivial, trivial, hfc, (fun _ h => h), (fun sheet le _ hne hseen _ _ _ _ => by
          rw [beq_false_of_ne hne, Bool.false_or] at hg
          cases h0 : findRemoteSheet ms.seenSheets p.1 <;> simp [h0] at hg hseen)⟩
      | false =>
        simp only [Bool.false_eq_true, ↓reduceIte]
        cases hp2 : p.2 with
        | forgotten sq =>
          dsimp only
          exact ⟨rfl, rfl, rfl, rfl, hfc, (fun _ h => h), (fun sheet _ heq => by
            have := congrArg Prod.snd heq; rw [hp2] at this; cases this)⟩
        | active sheet0 =>
          dsimp only
          have hl := hland sheet0.landed ms hfc
          exact ⟨hl.1, hl.2.1, hl.2.2.1, hl.2.2.2.1, hl.2.2.2.2.1, hl.2.2.2.2.2.1,
            (fun sheet le heq _ _ hmem hch hlt hvi => by
              have hsEq : sheet0 = sheet := by
                have := congrArg Prod.snd heq; rw [hp2] at this; exact RemoteSheet.active.inj this
              subst hsEq; exact hl.2.2.2.2.2.2 le hmem hch hlt hvi)⟩
    have hr := ih _ hst.2.2.2.2.1
    refine ⟨hr.1.trans hst.1, hr.2.1.trans hst.2.1, hr.2.2.1.trans hst.2.2.1, hr.2.2.2.1.trans hst.2.2.2.1,
      hr.2.2.2.2.1, (fun v hv => hr.2.2.2.2.2.1 v (hst.2.2.2.2.2.1 v hv)), (fun other sheet le hmem hne hseen hle hch hlt hvi => ?_)⟩
    simp only [List.mem_cons] at hmem
    rcases hmem with hhead | htail
    · have hp1 : p.1 = other := congrArg Prod.fst hhead.symm
      subst hp1
      exact hr.2.2.2.2.2.1 _ (hst.2.2.2.2.2.2 sheet le hhead.symm hne hseen hle hch hlt hvi)
    · exact hr.2.2.2.2.2.2 other sheet le htail hne (hst.2.1.symm ▸ hseen) hle hch hlt
        (by rcases hvi with ⟨vs, ow, base, h1, h2, h3⟩; exact ⟨vs, ow, base, h1, h2, hst.1.symm ▸ h3⟩)

end Multi
