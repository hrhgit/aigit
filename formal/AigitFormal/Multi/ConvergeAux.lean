import AigitFormal.Multi.Live

/-!
# Multi-machine protocol: Helpers for Property 2 (`靠拢`)

Defines `trunkSyncRound` and `machineReady`, and proves frame / preservation / base-case lemmas:
* `run_append`, `trunkSyncRound_normal`, `trunkSyncRound_trunkInv`
* `trunkSyncRound_preserves_other_machine`, `trunkSyncRound_preserves_ready`
* `trunkSyncRound_empty_remote`, `trunkSyncRound_fast_forward`
-/

namespace Multi

/-- The four trunk-sync micro-steps of one uninterrupted round on machine `m`:
pull, compute merge (or one lost-race revert), push (without lost answer), advance local trunk. -/
def trunkSyncRound (m : MachineId) : List Act :=
  [.syncPull m, .syncComputeMerge m, .syncPush m false, .syncAdvanceLocal m]

/-- Machine `m` is online and neither locally nor remotely marked forgotten. -/
def machineReady (s : State) (m : MachineId) : Prop :=
  (s.machines m).online = true ∧
  (s.machines m).forgotten = false ∧
  findRemoteSheet s.remote.sheets m ≠ some .forgotten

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

private theorem findRemoteSheet_upsert_self :
    ∀ (sheets : List (MachineId × RemoteSheet)) (m : MachineId) (rs : RemoteSheet),
      findRemoteSheet (upsertRemoteSheet sheets m rs) m = some rs
  | [], m, rs => by unfold upsertRemoteSheet findRemoteSheet; simp
  | (k, v) :: rest, m, rs => by
    unfold upsertRemoteSheet
    cases hkm : (k == m) with
    | true =>
      simp only [↓reduceIte]; unfold findRemoteSheet; simp
    | false =>
      simp only [Bool.false_eq_true, ↓reduceIte]; unfold findRemoteSheet
      simp only [List.find?_cons, hkm]
      exact findRemoteSheet_upsert_self rest m rs

theorem revertWithBlockers_other_machine {s : State} {m m' : MachineId} (hne : m' ≠ m) :
    ∀ locals fuel target,
      (revertWithBlockers {} s m locals fuel target).machines m' = s.machines m' ∧
      (revertWithBlockers {} s m locals fuel target).remote = s.remote := by
  intro locals fuel
  induction fuel with
  | zero =>
    intro _; unfold revertWithBlockers; dsimp only
    exact ⟨updMachine_other hne, rfl⟩
  | succ k ih =>
    intro target
    unfold revertWithBlockers; dsimp only
    cases hk : kernelRevertLanding {} s m target (some m) with
    | mk s1 opt =>
      cases opt with
      | some bf =>
        dsimp only
        split
        · exact ih _
        · exact ⟨updMachine_other hne, rfl⟩
      | none =>
        dsimp only
        have hkr : s1.machines m' = s.machines m' ∧ s1.remote = s.remote := by
          unfold kernelRevertLanding at hk; dsimp only at hk
          cases hcl : commitLanding s.dag target with
          | none => rw [hcl] at hk; injection hk with h _; rw [← h]; exact ⟨rfl, rfl⟩
          | some p =>
            cases hfp : firstParent s.dag target with
            | none => rw [hcl, hfp] at hk; injection hk with h _; rw [← h]; exact ⟨rfl, rfl⟩
            | some lp =>
              rw [hcl, hfp] at hk; dsimp only at hk
              split at hk
              · injection hk with h _; rw [← h]; exact ⟨rfl, rfl⟩
              · split at hk
                · injection hk with h _; rw [← h]; exact ⟨rfl, rfl⟩
                · split at hk
                  · injection hk with h _; rw [← h]; exact ⟨rfl, rfl⟩
                  · cases hm : merge3Tree (treeOf s.dag target) (treeOf s.dag lp)
                        (treeOf s.dag (s.machines m).main) with
                    | conflict _ => rw [hm] at hk; cases hk
                    | ok _ =>
                      rw [hm] at hk; dsimp only at hk; injection hk with h _; rw [← h]
                      exact ⟨updMachine_other hne, rfl⟩
        exact ⟨by rw [updMachine_other hne, hkr.1], hkr.2⟩

theorem revertWithBlockers_self_meta {s : State} {m : MachineId} :
    ∀ locals fuel target,
      ((revertWithBlockers {} s m locals fuel target).machines m).online = (s.machines m).online ∧
      ((revertWithBlockers {} s m locals fuel target).machines m).forgotten = (s.machines m).forgotten ∧
      (revertWithBlockers {} s m locals fuel target).remote = s.remote := by
  intro locals fuel
  induction fuel with
  | zero =>
    intro _; unfold revertWithBlockers; dsimp only
    exact ⟨by simp [updMachine_same], by simp [updMachine_same], rfl⟩
  | succ k ih =>
    intro target
    unfold revertWithBlockers; dsimp only
    cases hk : kernelRevertLanding {} s m target (some m) with
    | mk s1 opt =>
      cases opt with
      | some bf =>
        dsimp only
        split
        · exact ih _
        · exact ⟨by simp [updMachine_same], by simp [updMachine_same], rfl⟩
      | none =>
        dsimp only
        have hkr : (s1.machines m).online = (s.machines m).online ∧
            (s1.machines m).forgotten = (s.machines m).forgotten ∧ s1.remote = s.remote := by
          unfold kernelRevertLanding at hk; dsimp only at hk
          cases hcl : commitLanding s.dag target with
          | none => rw [hcl] at hk; injection hk with h _; rw [← h]; exact ⟨rfl, rfl, rfl⟩
          | some p =>
            cases hfp : firstParent s.dag target with
            | none => rw [hcl, hfp] at hk; injection hk with h _; rw [← h]; exact ⟨rfl, rfl, rfl⟩
            | some lp =>
              rw [hcl, hfp] at hk; dsimp only at hk
              split at hk
              · injection hk with h _; rw [← h]; exact ⟨rfl, rfl, rfl⟩
              · split at hk
                · injection hk with h _; rw [← h]; exact ⟨rfl, rfl, rfl⟩
                · split at hk
                  · injection hk with h _; rw [← h]; exact ⟨rfl, rfl, rfl⟩
                  · cases hm : merge3Tree (treeOf s.dag target) (treeOf s.dag lp)
                        (treeOf s.dag (s.machines m).main) with
                    | conflict _ => rw [hm] at hk; cases hk
                    | ok _ =>
                      rw [hm] at hk; dsimp only at hk; injection hk with h _; rw [← h]
                      exact ⟨by simp [updMachine_same, reconcileChangesOnMain],
                        by simp [updMachine_same, reconcileChangesOnMain], rfl⟩
        exact ⟨by simp [updMachine_same, hkr.1], by simp [updMachine_same, hkr.2.1], hkr.2.2⟩

private theorem doSyncComputeMerge_other {s : State} {m m' : MachineId} (hne : m' ≠ m) :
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
            | conflict _ =>
              dsimp only
              split
              · exact revertWithBlockers_other_machine hne _ _ _
              · exact ⟨updMachine_other hne, rfl⟩

private theorem doSyncComputeMerge_self_meta {s : State} {m : MachineId} :
    ((doSyncComputeMerge {} s m).machines m).online = (s.machines m).online ∧
    ((doSyncComputeMerge {} s m).machines m).forgotten = (s.machines m).forgotten ∧
    (doSyncComputeMerge {} s m).remote = s.remote := by
  unfold doSyncComputeMerge; dsimp only
  split
  · exact ⟨rfl, rfl, rfl⟩
  · cases (s.machines m).sync.lastShared with
    | none => exact ⟨by simp [updMachine_same], by simp [updMachine_same], rfl⟩
    | some sh =>
      dsimp only
      split
      · exact ⟨by simp [updMachine_same], by simp [updMachine_same], rfl⟩
      · split
        · exact ⟨by simp [updMachine_same], by simp [updMachine_same], rfl⟩
        · split
          · simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
            exact ⟨by simp [updMachine_same], by simp [updMachine_same], trivial⟩
          · cases merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
                (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
            | ok _ =>
              simp only [Bool.false_eq_true, ↓reduceIte]
              exact ⟨by simp [updMachine_same], by simp [updMachine_same], trivial⟩
            | conflict _ =>
              dsimp only
              split
              · exact revertWithBlockers_self_meta _ _ _
              · exact ⟨by simp [updMachine_same], by simp [updMachine_same], rfl⟩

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

theorem trunkSyncRound_preserves_ready {s : State} {m m' : MachineId}
    (hm : machineReady s m) (hm' : machineReady s m') :
    machineReady (run {} s (trunkSyncRound m)) m' := by
  rcases hm with ⟨hon, hnf, hnrf⟩
  have hnotFBeq : (findRemoteSheet s.remote.sheets m == some .forgotten) = false := beq_false_of_ne hnrf
  simp only [trunkSyncRound, run, List.foldl_cons, List.foldl_nil, step]
  let s1 := doSyncPull {} s m
  have hs1 : (s1.machines m).online = true ∧ (s1.machines m).forgotten = false ∧ s1.remote = s.remote := by
    change ((doSyncPull {} s m).machines m).online = true ∧
      ((doSyncPull {} s m).machines m).forgotten = false ∧ (doSyncPull {} s m).remote = s.remote
    unfold doSyncPull; dsimp only
    simp only [hon, hnf, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hnotFBeq]
    exact ⟨by simp [updMachine_same], by simp [updMachine_same], trivial⟩
  let s2 := doSyncComputeMerge {} s1 m
  have hs2 : (s2.machines m).online = true ∧ (s2.machines m).forgotten = false ∧ s2.remote = s.remote := by
    have hcm := doSyncComputeMerge_self_meta (s := s1) (m := m)
    exact ⟨hcm.1.trans hs1.1, hcm.2.1.trans hs1.2.1, hcm.2.2.trans hs1.2.2⟩
  let s3 := doSyncPush {} s2 m false
  have hs3_self : (s3.machines m).online = true ∧ (s3.machines m).forgotten = false ∧
      findRemoteSheet s3.remote.sheets m ≠ some .forgotten := by
    change ((doSyncPush {} s2 m false).machines m).online = true ∧
      ((doSyncPush {} s2 m false).machines m).forgotten = false ∧
      findRemoteSheet (doSyncPush {} s2 m false).remote.sheets m ≠ some .forgotten
    unfold doSyncPush; dsimp only
    simp only [hs2.1, hs2.2.1, hs2.2.2, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hnotFBeq]
    refine ⟨by simp [updMachine_same], by simp [updMachine_same], ?_⟩
    rw [findRemoteSheet_upsert_self]; intro h; cases h
  have hs4_rem : (doSyncAdvanceLocal {} s3 m).remote = s3.remote := by
    unfold doSyncAdvanceLocal; dsimp only
    split
    · rfl
    · cases (s3.machines m).sync.lastShared with
      | none => rfl
      | some sh =>
        simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
        unfold kernelAdvanceShared; dsimp only; split <;> rfl
  change machineReady (doSyncAdvanceLocal {} s3 m) m'
  by_cases heq : m' = m
  · subst heq
    have hs4_self : ((doSyncAdvanceLocal {} s3 m').machines m').online = true ∧
        ((doSyncAdvanceLocal {} s3 m').machines m').forgotten = false := by
      unfold doSyncAdvanceLocal; dsimp only
      simp only [hs3_self.2.1, Bool.false_eq_true, ↓reduceIte]
      cases (s3.machines m').sync.lastShared with
      | none => exact ⟨hs3_self.1, hs3_self.2.1⟩
      | some sh =>
        simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
        unfold kernelAdvanceShared; dsimp only
        split
        · exact ⟨hs3_self.1, hs3_self.2.1⟩
        · exact ⟨by simp [updMachine_same, reconcileChangesOnMain, hs3_self.1],
            by simp [updMachine_same, reconcileChangesOnMain, hs3_self.2.1]⟩
    exact ⟨hs4_self.1, hs4_self.2, by rw [hs4_rem]; exact hs3_self.2.2⟩
  · have hmach : (doSyncAdvanceLocal {} s3 m).machines m' = s.machines m' :=
      trunkSyncRound_preserves_other_machine heq
    have hsheet3 : findRemoteSheet s3.remote.sheets m' = findRemoteSheet s.remote.sheets m' := by
      change findRemoteSheet (doSyncPush {} s2 m false).remote.sheets m' = _
      unfold doSyncPush; dsimp only
      simp only [hs2.1, hs2.2.1, hs2.2.2, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hnotFBeq]
      exact findRemoteSheet_upsert_other s.remote.sheets heq _
    exact ⟨by rw [hmach]; exact hm'.1, by rw [hmach]; exact hm'.2.1,
      by rw [hs4_rem, hsheet3]; exact hm'.2.2⟩

/-- When `remote.shared = none`, one `trunkSyncRound m` initializes `remote.shared` to `m.main`
and converges `m`. -/
theorem trunkSyncRound_empty_remote {s : State} {m : MachineId}
    (hrem : s.remote.shared = none) (hm : machineReady s m) :
    let s' := run {} s (trunkSyncRound m)
    s'.remote.shared = some (s.machines m).main ∧ (s'.machines m).main = (s.machines m).main := by
  rcases hm with ⟨hon, hnf, hnrf⟩
  have hnotFBeq : (findRemoteSheet s.remote.sheets m == some .forgotten) = false := beq_false_of_ne hnrf
  simp only [trunkSyncRound, run, List.foldl_cons, List.foldl_nil, step]
  unfold doSyncPull; dsimp only
  simp only [hon, hnf, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hnotFBeq]
  unfold doSyncComputeMerge; dsimp only
  simp only [updMachine_same, Bool.false_eq_true, ↓reduceIte, hrem]
  unfold doSyncPush; dsimp only
  simp only [updMachine_same, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
    hnotFBeq, hrem]
  unfold doSyncAdvanceLocal; dsimp only
  simp only [updMachine_same, Bool.false_eq_true, ↓reduceIte, Bool.false_and]
  unfold kernelAdvanceShared; dsimp only
  simp only [updMachine_same, beq_self_eq_true, Bool.true_or, ↓reduceIte]
  exact ⟨trivial, trivial⟩

/-- When `m.main` is already an ancestor of `remote.shared = some sh`, one `trunkSyncRound m`
converges `m` to `sh` without changing `remote.shared`. -/
theorem trunkSyncRound_fast_forward {s : State} (ht : TrunkInv s) {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh) (hm : machineReady s m)
    (hanc : isAncestor s.dag (s.machines m).main sh = true) :
    let s' := run {} s (trunkSyncRound m)
    s'.remote.shared = some sh ∧ (s'.machines m).main = sh := by
  rcases hm with ⟨hon, hnf, hnrf⟩
  have hnotFBeq : (findRemoteSheet s.remote.sheets m == some .forgotten) = false := beq_false_of_ne hnrf
  simp only [trunkSyncRound, run, List.foldl_cons, List.foldl_nil, step]
  unfold doSyncPull; dsimp only
  simp only [hon, hnf, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hnotFBeq]
  unfold doSyncComputeMerge; dsimp only
  simp only [updMachine_same, Bool.false_eq_true, ↓reduceIte, hrem]
  by_cases heq : (s.machines m).main = sh
  · have hbeq : ((s.machines m).main == sh) = true := beq_iff_eq.mpr heq
    simp only [hbeq, ↓reduceIte]
    unfold doSyncPush; dsimp only
    simp only [updMachine_same, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
      hnotFBeq, hrem, heq, bne_self_eq_false, Bool.and_false]
    unfold doSyncAdvanceLocal; dsimp only
    simp only [updMachine_same, Bool.false_eq_true, ↓reduceIte, Bool.false_and]
    unfold kernelAdvanceShared; dsimp only
    simp only [updMachine_same, beq_self_eq_true, Bool.true_or, ↓reduceIte]
    exact ⟨trivial, trivial⟩
  · have hbeq : ((s.machines m).main == sh) = false := beq_false_of_ne heq
    have hnotAnc : isAncestor s.dag sh (s.machines m).main = false := by
      cases h0 : isAncestor s.dag sh (s.machines m).main
      · rfl
      · exfalso; exact heq (isAncestor_antisymm ht.dagWf hanc h0)
    simp only [hbeq, hnotAnc, hanc, Bool.false_eq_true, ↓reduceIte, Bool.false_and]
    unfold doSyncPush; dsimp only
    simp only [updMachine_same, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
      hnotFBeq, hrem, hnotAnc, Bool.false_and]
    unfold doSyncAdvanceLocal; dsimp only
    simp only [updMachine_same, Bool.false_eq_true, ↓reduceIte, Bool.false_and]
    unfold kernelAdvanceShared; dsimp only
    simp only [updMachine_same, hbeq, hanc, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte]
    exact ⟨trivial, by simp [reconcileChangesOnMain]⟩

end Multi
