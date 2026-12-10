import AigitFormal.Multi.RollbackProg

/-!
# Multi-machine protocol: Helpers for Property 2 (`靠拢`, Round 2) (`ConvergeAux.lean`)

Defines `trunkSyncRound` and proves frame, preservation, and base-case lemmas for the Round 2
rollback-based protocol (`rollbackLostRace`, `inspectSelfSheet`, `dupMachine`, `preLandBlocked`):
* `run_append`, `trunkSyncRound_normal`, `trunkSyncRound_trunkInv`
* `doSyncComputeMerge_other`, `doSyncComputeMerge_self_meta`
* `trunkSyncRound_preserves_other_machine`, `trunkSyncRound_preserves_ready`,
  `trunkSyncRound_preserves_preLand`
* `trunkSyncRound_empty_remote`, `trunkSyncRound_fast_forward`, `trunkSyncRound_advances_ahead`
-/

namespace Multi

/-- The four trunk-sync micro-steps of one uninterrupted round on machine `m`:
pull, compute merge (or one lost-race rollback), push (without lost answer), advance local trunk. -/
def trunkSyncRound (m : MachineId) : List Act :=
  [.syncPull m, .syncComputeMerge m, .syncPush m false, .syncAdvanceLocal m]

theorem run_append (cfg : Cfg) (s : State) (xs ys : List Act) :
    run cfg s (xs ++ ys) = run cfg (run cfg s xs) ys :=
  List.foldl_append

theorem trunkSyncRound_normal (m : MachineId) :
    ∀ a ∈ trunkSyncRound m, a.isNormal = true := by
  intro a ha
  simp only [trunkSyncRound, List.mem_cons, List.not_mem_nil, or_false] at ha
  rcases ha with rfl | rfl | rfl | rfl <;> rfl

theorem trunkSyncRound_trunkInv {s : State} (ht : TrunkInv s) (m : MachineId) :
    TrunkInv (run {} s (trunkSyncRound m)) := by
  simp only [trunkSyncRound, run, List.foldl_cons, List.foldl_nil]
  have h1 := step_trunkInv ht (a := .syncPull m) rfl
  have h2 := step_trunkInv h1 (a := .syncComputeMerge m) rfl
  have h3 := step_trunkInv h2 (a := .syncPush m false) rfl
  exact step_trunkInv h3 (a := .syncAdvanceLocal m) rfl

theorem rollbackLostRace_other {s : State} {m m' : MachineId} (hne : m' ≠ m)
    (sh mb : CommitId) (cfiles : List FileId) :
    (rollbackLostRace {} s m sh mb cfiles).machines m' = s.machines m' ∧
    (rollbackLostRace {} s m sh mb cfiles).remote = s.remote := by
  unfold rollbackLostRace; dsimp only
  split
  · exact ⟨updMachine_other hne, rfl⟩
  · split
    · exact ⟨updMachine_other hne, rfl⟩
    · rename_i target _ _
      cases hrb : kernelRollback {} s m target (some m) with
      | preLandBlocked => exact ⟨updMachine_other hne, rfl⟩
      | noop => exact ⟨updMachine_other hne, rfl⟩
      | ok s' =>
        dsimp only
        unfold kernelRollback at hrb; dsimp only at hrb
        split at hrb; · cases hrb
        split at hrb; · cases hrb
        split at hrb; · cases hrb
        injection hrb with heq; subst heq
        exact ⟨by dsimp only; rw [updMachine_other hne, updMachine_other hne], rfl⟩

theorem rollbackLostRace_self_meta {s : State} {m : MachineId}
    (sh mb : CommitId) (cfiles : List FileId) :
    ((rollbackLostRace {} s m sh mb cfiles).machines m).online = (s.machines m).online ∧
    ((rollbackLostRace {} s m sh mb cfiles).machines m).forgotten = (s.machines m).forgotten ∧
    ((rollbackLostRace {} s m sh mb cfiles).machines m).dupMachine = (s.machines m).dupMachine ∧
    ((rollbackLostRace {} s m sh mb cfiles).machines m).site = (s.machines m).site ∧
    ((rollbackLostRace {} s m sh mb cfiles).machines m).preLandBlocksRollback = (s.machines m).preLandBlocksRollback ∧
    (rollbackLostRace {} s m sh mb cfiles).remote = s.remote := by
  unfold rollbackLostRace; dsimp only
  split
  · exact ⟨by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same],
      by simp [updMachine_same], by simp [updMachine_same], rfl⟩
  · split
    · exact ⟨by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same],
        by simp [updMachine_same], by simp [updMachine_same], rfl⟩
    · rename_i target _ _
      cases hrb : kernelRollback {} s m target (some m) with
      | preLandBlocked =>
        exact ⟨by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same],
          by simp [updMachine_same], by simp [updMachine_same], rfl⟩
      | noop =>
        exact ⟨by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same],
          by simp [updMachine_same], by simp [updMachine_same], rfl⟩
      | ok s' =>
        dsimp only
        unfold kernelRollback at hrb; dsimp only at hrb
        split at hrb; · cases hrb
        split at hrb; · cases hrb
        split at hrb; · cases hrb
        injection hrb with heq; subst heq
        exact ⟨by simp [updMachine_same, reconcileChangesOnMain],
          by simp [updMachine_same, reconcileChangesOnMain],
          by simp [updMachine_same, reconcileChangesOnMain],
          by simp [updMachine_same, reconcileChangesOnMain],
          by simp [updMachine_same, reconcileChangesOnMain], rfl⟩

theorem doSyncComputeMerge_other {s : State} {m m' : MachineId} (hne : m' ≠ m) :
    (doSyncComputeMerge {} s m).machines m' = s.machines m' ∧
    (doSyncComputeMerge {} s m).remote = s.remote := by
  unfold doSyncComputeMerge; dsimp only
  split
  · exact ⟨rfl, rfl⟩
  · cases (s.machines m).sync.lastShared with
    | none => exact ⟨updMachine_other hne, rfl⟩
    | some sh =>
      dsimp only
      split
      · exact ⟨updMachine_other hne, rfl⟩
      · split
        · exact ⟨updMachine_other hne, rfl⟩
        · split
          · simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
            exact ⟨updMachine_other hne, trivial⟩
          · cases merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
                (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
            | ok _ =>
              simp only [Bool.false_eq_true, ↓reduceIte]
              exact ⟨updMachine_other hne, trivial⟩
            | conflict cfiles =>
              simp only [Bool.false_eq_true, ↓reduceIte]
              exact rollbackLostRace_other hne sh (mergeBase s.dag sh (s.machines m).main) cfiles

theorem doSyncComputeMerge_self_meta {s : State} {m : MachineId} :
    ((doSyncComputeMerge {} s m).machines m).online = (s.machines m).online ∧
    ((doSyncComputeMerge {} s m).machines m).forgotten = (s.machines m).forgotten ∧
    ((doSyncComputeMerge {} s m).machines m).dupMachine = (s.machines m).dupMachine ∧
    ((doSyncComputeMerge {} s m).machines m).site = (s.machines m).site ∧
    ((doSyncComputeMerge {} s m).machines m).preLandBlocksRollback = (s.machines m).preLandBlocksRollback ∧
    (doSyncComputeMerge {} s m).remote = s.remote := by
  unfold doSyncComputeMerge; dsimp only
  split
  · exact ⟨rfl, rfl, rfl, rfl, rfl, rfl⟩
  · cases (s.machines m).sync.lastShared with
    | none =>
      exact ⟨by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same],
        by simp [updMachine_same], by simp [updMachine_same], rfl⟩
    | some sh =>
      dsimp only
      split
      · exact ⟨by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same],
          by simp [updMachine_same], by simp [updMachine_same], rfl⟩
      · split
        · exact ⟨by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same],
            by simp [updMachine_same], by simp [updMachine_same], rfl⟩
        · split
          · simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
            exact ⟨by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same],
              by simp [updMachine_same], by simp [updMachine_same], trivial⟩
          · cases merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
                (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
            | ok _ =>
              simp only [Bool.false_eq_true, ↓reduceIte]
              exact ⟨by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same],
                by simp [updMachine_same], by simp [updMachine_same], trivial⟩
            | conflict cfiles =>
              simp only [Bool.false_eq_true, ↓reduceIte]
              exact rollbackLostRace_self_meta sh (mergeBase s.dag sh (s.machines m).main) cfiles

theorem trunkSyncRound_preserves_other_machine {s : State} {m m' : MachineId} (hne : m' ≠ m) :
    (run {} s (trunkSyncRound m)).machines m' = s.machines m' := by
  simp only [trunkSyncRound, run, List.foldl_cons, List.foldl_nil, step]
  have h1 : (doSyncPull {} s m).machines m' = s.machines m' := by
    unfold doSyncPull; dsimp only
    split
    · rfl
    · split <;> exact updMachine_other hne
  have h2 : (doSyncComputeMerge {} (doSyncPull {} s m) m).machines m' = (doSyncPull {} s m).machines m' :=
    (doSyncComputeMerge_other hne).1
  have h3 : (doSyncPush {} (doSyncComputeMerge {} (doSyncPull {} s m) m) m false).machines m' =
      (doSyncComputeMerge {} (doSyncPull {} s m) m).machines m' := by
    unfold doSyncPush; dsimp only
    split
    · rfl
    · split
      · exact updMachine_other hne
      · split <;> exact updMachine_other hne
  have h4 : (doSyncAdvanceLocal {} (doSyncPush {} (doSyncComputeMerge {} (doSyncPull {} s m) m) m false) m).machines m' =
      (doSyncPush {} (doSyncComputeMerge {} (doSyncPull {} s m) m) m false).machines m' := by
    unfold doSyncAdvanceLocal; dsimp only
    split
    · rfl
    · cases ((doSyncPush {} (doSyncComputeMerge {} (doSyncPull {} s m) m) m false).machines m).sync.lastShared with
      | none => rfl
      | some sh =>
        simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
        unfold kernelAdvanceShared; dsimp only
        split
        · rfl
        · exact updMachine_other hne
  rw [h4, h3, h2, h1]

theorem trunkSyncRound_preserves_ready_and_preLand {s : State} {m m' : MachineId}
    (hm : machineReady s m) (hm' : machineReady s m') :
    machineReady (run {} s (trunkSyncRound m)) m' ∧
    ((run {} s (trunkSyncRound m)).machines m').preLandBlocksRollback = (s.machines m').preLandBlocksRollback := by
  rcases hm with ⟨hon, hnf, hnd, hself⟩
  rcases inspectSelfSheet_of_ready hself with ⟨hinOk, _, _, _, hinOn, hinFg, hinDup, hinSite, hinPlb⟩
  let s1 := doSyncPull {} s m
  have hs1 : (s1.machines m).online = true ∧ (s1.machines m).forgotten = false ∧
      (s1.machines m).dupMachine = false ∧ (s1.machines m).site = (s.machines m).site ∧
      (s1.machines m).preLandBlocksRollback = (s.machines m).preLandBlocksRollback ∧ s1.remote = s.remote := by
    dsimp only [s1]; unfold doSyncPull
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
      hinOk, updMachine_same, hinOn, hinFg, hinDup, hinSite, hinPlb]
    exact ⟨trivial, trivial, trivial, trivial, trivial, trivial⟩
  let s2 := doSyncComputeMerge {} s1 m
  have hcm := doSyncComputeMerge_self_meta (s := s1) (m := m)
  have hs2 : (s2.machines m).online = true ∧ (s2.machines m).forgotten = false ∧
      (s2.machines m).dupMachine = false ∧ (s2.machines m).site = (s.machines m).site ∧
      (s2.machines m).preLandBlocksRollback = (s.machines m).preLandBlocksRollback ∧ s2.remote = s.remote :=
    ⟨hcm.1.trans hs1.1, hcm.2.1.trans hs1.2.1, hcm.2.2.1.trans hs1.2.2.1,
      hcm.2.2.2.1.trans hs1.2.2.2.1, hcm.2.2.2.2.1.trans hs1.2.2.2.2.1, hcm.2.2.2.2.2.trans hs1.2.2.2.2.2⟩
  have hself2 : selfSheetOk s2 m := fun rs hrs => by
    rw [hs2.2.2.2.2.2] at hrs; rw [hs2.2.2.2.1]; exact hself rs hrs
  rcases inspectSelfSheet_of_ready hself2 with ⟨hin2Ok, _, _, _, hin2On, hin2Fg, hin2Dup, hin2Site, hin2Plb⟩
  let s3 := doSyncPush {} s2 m false
  have hs3_self : (s3.machines m).online = true ∧ (s3.machines m).forgotten = false ∧
      (s3.machines m).dupMachine = false ∧ (s3.machines m).site = (s.machines m).site ∧
      (s3.machines m).preLandBlocksRollback = (s.machines m).preLandBlocksRollback ∧
      selfSheetOk s3 m := by
    dsimp only [s3]; unfold doSyncPush
    simp only [hs2.1, hs2.2.1, hs2.2.2.1, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hin2Ok]
    split
    · simp only [updMachine_same, hin2On, hin2Fg, hin2Dup, hin2Site, hin2Plb,
        hs2.1, hs2.2.1, hs2.2.2.1, hs2.2.2.2.1, hs2.2.2.2.2.1]
      refine ⟨trivial, trivial, trivial, trivial, trivial, fun rs hrs => ?_⟩
      rw [findRemoteSheet_upsert_same] at hrs
      injection hrs with heq; subst heq
      refine ⟨_, rfl, ?_⟩
      unfold buildStatusSheetAt; simp
    · simp only [updMachine_same, hin2On, hin2Fg, hin2Dup, hin2Site, hin2Plb,
        hs2.1, hs2.2.1, hs2.2.2.1, hs2.2.2.2.1, hs2.2.2.2.2.1]
      refine ⟨trivial, trivial, trivial, trivial, trivial, fun rs hrs => ?_⟩
      simp only [updMachine_same]
      rw [hs2.2.2.2.2.2] at hrs; exact hself rs hrs
  have hs4_rem : (doSyncAdvanceLocal {} s3 m).remote = s3.remote := by
    unfold doSyncAdvanceLocal; dsimp only
    split
    · rfl
    · cases (s3.machines m).sync.lastShared with
      | none => rfl
      | some sh =>
        simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
        unfold kernelAdvanceShared; dsimp only; split <;> rfl
  change machineReady (doSyncAdvanceLocal {} s3 m) m' ∧
    ((doSyncAdvanceLocal {} s3 m).machines m').preLandBlocksRollback = (s.machines m').preLandBlocksRollback
  by_cases heq : m' = m
  · subst heq
    have hs4_self : ((doSyncAdvanceLocal {} s3 m').machines m').online = true ∧
        ((doSyncAdvanceLocal {} s3 m').machines m').forgotten = false ∧
        ((doSyncAdvanceLocal {} s3 m').machines m').dupMachine = false ∧
        ((doSyncAdvanceLocal {} s3 m').machines m').site = (s.machines m').site ∧
        ((doSyncAdvanceLocal {} s3 m').machines m').preLandBlocksRollback = (s.machines m').preLandBlocksRollback := by
      unfold doSyncAdvanceLocal; dsimp only
      simp only [hs3_self.2.1, hs3_self.2.2.1, Bool.or_false, Bool.false_eq_true, ↓reduceIte]
      cases (s3.machines m').sync.lastShared with
      | none => exact ⟨hs3_self.1, hs3_self.2.1, hs3_self.2.2.1, hs3_self.2.2.2.1, hs3_self.2.2.2.2.1⟩
      | some sh =>
        simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
        unfold kernelAdvanceShared; dsimp only
        split
        · exact ⟨hs3_self.1, hs3_self.2.1, hs3_self.2.2.1, hs3_self.2.2.2.1, hs3_self.2.2.2.2.1⟩
        · exact ⟨by simp [updMachine_same, reconcileChangesOnMain, hs3_self.1],
            by simp [updMachine_same, reconcileChangesOnMain, hs3_self.2.1],
            by simp [updMachine_same, reconcileChangesOnMain, hs3_self.2.2.1],
            by simp [updMachine_same, reconcileChangesOnMain, hs3_self.2.2.2.1],
            by simp [updMachine_same, reconcileChangesOnMain, hs3_self.2.2.2.2.1]⟩
    exact ⟨⟨hs4_self.1, hs4_self.2.1, hs4_self.2.2.1, fun rs hrs => by
      rw [hs4_rem] at hrs; rw [hs4_self.2.2.2.1, ← hs3_self.2.2.2.1]; exact hs3_self.2.2.2.2.2 rs hrs⟩,
      hs4_self.2.2.2.2⟩
  · have hmach : (doSyncAdvanceLocal {} s3 m).machines m' = s.machines m' :=
      trunkSyncRound_preserves_other_machine heq
    have hsheet3 : findRemoteSheet s3.remote.sheets m' = findRemoteSheet s.remote.sheets m' := by
      dsimp only [s3]; unfold doSyncPush
      simp only [hs2.1, hs2.2.1, hs2.2.2.1, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hin2Ok]
      split
      · rw [hs2.2.2.2.2.2]; exact findRemoteSheet_upsert_other s.remote.sheets _ heq
      · exact congrArg (fun r => findRemoteSheet r.sheets m') hs2.2.2.2.2.2
    exact ⟨⟨by rw [hmach]; exact hm'.1, by rw [hmach]; exact hm'.2.1, by rw [hmach]; exact hm'.2.2.1,
      fun rs hrs => by rw [hs4_rem, hsheet3] at hrs; rw [hmach]; exact hm'.2.2.2 rs hrs⟩,
      by rw [hmach]⟩

theorem trunkSyncRound_preserves_ready {s : State} {m m' : MachineId}
    (hm : machineReady s m) (hm' : machineReady s m') :
    machineReady (run {} s (trunkSyncRound m)) m' :=
  (trunkSyncRound_preserves_ready_and_preLand hm hm').1

/-- When `remote.shared = none`, one `trunkSyncRound m` initializes `remote.shared` to `m.main`
and converges `m`. -/
theorem trunkSyncRound_empty_remote {s : State} {m : MachineId}
    (hrem : s.remote.shared = none) (hm : machineReady s m) :
    let s' := run {} s (trunkSyncRound m)
    s'.remote.shared = some (s.machines m).main ∧ (s'.machines m).main = (s.machines m).main := by
  rcases hm with ⟨hon, hnf, hnd, hself⟩
  rcases inspectSelfSheet_of_ready hself with ⟨hinOk, hinMain, _, _, hinOn, hinFg, hinDup, hinSite, _⟩
  let s1 := doSyncPull {} s m
  have hs1 : s1.dag = s.dag ∧ s1.remote = s.remote ∧ (s1.machines m).main = (s.machines m).main ∧
      (s1.machines m).online = true ∧ (s1.machines m).forgotten = false ∧
      (s1.machines m).dupMachine = false ∧ (s1.machines m).site = (s.machines m).site ∧
      (s1.machines m).sync.lastShared = none := by
    dsimp only [s1]; unfold doSyncPull
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
      hinOk, updMachine_same, hinMain, hinOn, hinFg, hinDup, hinSite, hrem]
    exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
  let s2 := doSyncComputeMerge {} s1 m
  have hs2 : s2.dag = s.dag ∧ s2.remote = s.remote ∧ (s2.machines m).main = (s.machines m).main ∧
      (s2.machines m).online = true ∧ (s2.machines m).forgotten = false ∧
      (s2.machines m).dupMachine = false ∧ (s2.machines m).site = (s.machines m).site ∧
      (s2.machines m).sync.pendingMerge = some (s.machines m).main := by
    dsimp only [s2]; unfold doSyncComputeMerge
    simp only [hs1.2.2.2.2.1, hs1.2.2.2.2.2.1, hs1.2.2.2.2.2.2.2, Bool.or_false,
      Bool.false_eq_true, ↓reduceIte, updMachine_same, hs1.1, hs1.2.1, hs1.2.2.1, hs1.2.2.2.1,
      hs1.2.2.2.2.2.2.1]
    exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
  rcases hs2 with ⟨h2dag, h2rem, h2main, h2on, h2fg, h2dup, h2site, h2pm⟩
  rcases inspectSelfSheet_of_ready (s := s2) (m := m) (fun rs hrs => by
    rw [h2rem] at hrs; rw [h2site]; exact hself rs hrs) with
    ⟨hin2Ok, hin2Main, _, _, _, hin2Fg, hin2Dup, _, _⟩
  let s3 := doSyncPush {} s2 m false
  have hpt2 : pushTargetOf s2 m = some (s.machines m).main := by
    unfold pushTargetOf; dsimp only; rw [h2pm]
  have hs3 : s3.remote.shared = some (s.machines m).main ∧ (s3.machines m).main = (s.machines m).main ∧
      (s3.machines m).forgotten = false ∧ (s3.machines m).dupMachine = false ∧
      (s3.machines m).sync.lastShared = some (s.machines m).main := by
    dsimp only [s3]; unfold doSyncPush
    simp only [h2on, h2fg, h2dup, Bool.not_true, Bool.false_or,
      Bool.false_eq_true, ↓reduceIte, hin2Ok, hpt2, h2rem, hrem]
    split
    · simp only [updMachine_same, hin2Main, hin2Fg, hin2Dup, h2main, h2fg, h2dup]
      exact ⟨trivial, trivial, trivial, trivial, trivial⟩
    · simp only [updMachine_same, hin2Main, hin2Fg, hin2Dup, h2main, h2fg, h2dup]
      exact ⟨trivial, trivial, trivial, trivial, trivial⟩
  change (doSyncAdvanceLocal {} s3 m).remote.shared = some (s.machines m).main ∧
    ((doSyncAdvanceLocal {} s3 m).machines m).main = (s.machines m).main
  unfold doSyncAdvanceLocal kernelAdvanceShared
  simp only [hs3.2.2.1, hs3.2.2.2.1, hs3.2.2.2.2, hs3.2.1, hs3.1, Bool.or_false, Bool.false_and,
    beq_self_eq_true, Bool.true_or, Bool.false_eq_true, ↓reduceIte]
  exact ⟨trivial, trivial⟩

/-- When `m.main` is already an ancestor of `remote.shared = some sh`, one `trunkSyncRound m`
converges `m` to `sh` without changing `remote.shared`. -/
theorem trunkSyncRound_fast_forward {s : State} (ht : TrunkInv s) {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh) (hm : machineReady s m)
    (hanc : isAncestor s.dag (s.machines m).main sh = true) :
    let s' := run {} s (trunkSyncRound m)
    s'.remote.shared = some sh ∧ (s'.machines m).main = sh := by
  rcases hm with ⟨hon, hnf, hnd, hself⟩
  rcases inspectSelfSheet_of_ready hself with ⟨hinOk, hinMain, _, _, hinOn, hinFg, hinDup, hinSite, _⟩
  let s1 := doSyncPull {} s m
  have hs1 : s1.dag = s.dag ∧ s1.remote = s.remote ∧ (s1.machines m).main = (s.machines m).main ∧
      (s1.machines m).online = true ∧ (s1.machines m).forgotten = false ∧
      (s1.machines m).dupMachine = false ∧ (s1.machines m).site = (s.machines m).site ∧
      (s1.machines m).sync.lastShared = some sh := by
    dsimp only [s1]; unfold doSyncPull
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
      hinOk, updMachine_same, hinMain, hinOn, hinFg, hinDup, hinSite, hrem]
    exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
  let s2 := doSyncComputeMerge {} s1 m
  have hs2 : s2.dag = s.dag ∧ s2.remote = s.remote ∧ (s2.machines m).main = (s.machines m).main ∧
      (s2.machines m).online = true ∧ (s2.machines m).forgotten = false ∧
      (s2.machines m).dupMachine = false ∧ (s2.machines m).site = (s.machines m).site ∧
      (s2.machines m).sync.lastShared = some sh ∧ (s2.machines m).sync.pendingMerge = none := by
    dsimp only [s2]; unfold doSyncComputeMerge
    simp only [hs1.2.2.2.2.1, hs1.2.2.2.2.2.1, hs1.2.2.2.2.2.2.2, Bool.or_false,
      Bool.false_eq_true, ↓reduceIte, hs1.1, hs1.2.2.1]
    by_cases heq : (s.machines m).main = sh
    · simp only [beq_iff_eq.mpr heq, ↓reduceIte, updMachine_same, hs1.2.1, hs1.2.2.2.1,
        hs1.2.2.2.2.2.2.1]
      exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
    · have hnotAnc : isAncestor s.dag sh (s.machines m).main = false := by
        cases h0 : isAncestor s.dag sh (s.machines m).main; rfl
        exact absurd (isAncestor_antisymm ht.dagWf hanc h0) heq
      simp only [beq_false_of_ne heq, hnotAnc, hanc, Bool.false_and, Bool.false_eq_true, ↓reduceIte,
        updMachine_same, hs1.2.1, hs1.2.2.2.1, hs1.2.2.2.2.2.2.1]
      exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
  rcases hs2 with ⟨h2dag, h2rem, h2main, h2on, h2fg, h2dup, h2site, h2ls, h2pm⟩
  have hpt2 : pushTargetOf s2 m = none := by
    unfold pushTargetOf; dsimp only
    rw [h2pm, h2ls, h2dag, h2main]
    by_cases heq : (s.machines m).main = sh
    · simp [heq]
    · have hnotAnc : isAncestor s.dag sh (s.machines m).main = false := by
        cases h0 : isAncestor s.dag sh (s.machines m).main; rfl
        exact absurd (isAncestor_antisymm ht.dagWf hanc h0) heq
      simp [hnotAnc]
  rcases inspectSelfSheet_of_ready (s := s2) (m := m) (fun rs hrs => by
    rw [h2rem] at hrs; rw [h2site]; exact hself rs hrs) with
    ⟨hin2Ok, hin2Main, _, _, _, hin2Fg, hin2Dup, _, _⟩
  let s3 := doSyncPush {} s2 m false
  have hs3 : s3.dag = s.dag ∧ s3.remote.shared = some sh ∧ (s3.machines m).main = (s.machines m).main ∧
      (s3.machines m).forgotten = false ∧ (s3.machines m).dupMachine = false ∧
      (s3.machines m).sync.lastShared = some sh := by
    dsimp only [s3]; unfold doSyncPush
    simp only [h2on, h2fg, h2dup, Bool.not_true, Bool.false_or,
      Bool.false_eq_true, ↓reduceIte, hin2Ok, hpt2]
    split
    · simp only [updMachine_same, hin2Main, hin2Fg, hin2Dup, h2dag, h2rem, hrem, h2main, h2fg, h2dup, h2ls]
      exact ⟨trivial, trivial, trivial, trivial, trivial, trivial⟩
    · simp only [updMachine_same, hin2Main, hin2Fg, hin2Dup, h2dag, h2rem, hrem, h2main, h2fg, h2dup, h2ls]
      exact ⟨trivial, trivial, trivial, trivial, trivial, trivial⟩
  change (doSyncAdvanceLocal {} s3 m).remote.shared = some sh ∧
    ((doSyncAdvanceLocal {} s3 m).machines m).main = sh
  unfold doSyncAdvanceLocal kernelAdvanceShared
  simp only [hs3.2.2.2.1, hs3.2.2.2.2.1, hs3.2.2.2.2.2, hs3.1, hs3.2.2.1, hanc, Bool.or_false,
    Bool.false_and, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  by_cases heq : (s.machines m).main = sh
  · simp only [heq, beq_self_eq_true, ↓reduceIte, hs3.2.1, hs3.2.2.1]; exact ⟨trivial, trivial⟩
  · simp only [beq_false_of_ne heq, Bool.false_eq_true, ↓reduceIte, hs3.2.1, updMachine_same, reconcileChangesOnMain]
    exact ⟨trivial, trivial⟩

end Multi
