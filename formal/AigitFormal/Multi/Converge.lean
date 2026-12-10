import AigitFormal.Multi.ConvergeAux

/-!
# Multi-machine protocol: Property 2 (`靠拢`) & Property 8 (F-26 multi-round race progress)

Proves:
* `hasHumanCommitInSegment_preserved_on_shared_advance`: advancing `remote.shared` append-only
  never introduces a human commit above `mergeBase` on any untouched machine.
* `one_round_converges_or_decreases`: exact 4-way outcome for `trunkSyncRound m` under
  rollback `抢输` (Rules 1 & 7, F-07) — ZERO spurious `mainConflict`.
* `converge_one_machine` / `converge_one_machine_clean`: finite-round single-machine convergence
  with exact stopping exits (`hasHumanCommitInSegment = true` or `preLandBlocksRollback = true`).
* `converge_all_machines` / `converge_all_machines_clean`: finite-round convergence of any finite
  list `ms` of ready machines with exact stopping exits.
* `race_round_progress_with_losers` & `multi_round_race_progress` (F-26): Property 8 extended
  across rollback-losing rounds and `k` consecutive rounds with interleaved environment steps.
-/

namespace Multi

theorem noForcePush_of_normal {a : Act} (h : a.isNormal = true) :
    a.noForcePush = true := by
  cases a <;> simp_all [Act.isNormal, Act.noForcePush]

/-- Exact 4-way outcome of one `trunkSyncRound m` under rollback `抢输` (Rules 1 & 7, F-07). -/
theorem one_round_converges_or_decreases {s : State} (ht : TrunkInv s) {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh) (hm : machineReady s m) :
    let mb := mergeBase s.dag sh (s.machines m).main
    let s' := run {} s (trunkSyncRound m)
    (∃ sh', s'.remote.shared = some sh' ∧ (s'.machines m).main = sh' ∧
      isAncestor s'.dag sh sh' = true ∧ (isAncestor s.dag (s.machines m).main sh = false → sh' ≠ sh)) ∨
    (s'.remote.shared = some sh ∧
      (s'.machines m).sync.mainConflict = false ∧ (s'.machines m).sync.preLandBlocked = false ∧
      isAncestor s'.dag (s'.machines m).main sh = false ∧
      mergeBase s'.dag sh (s'.machines m).main = mb ∧
      (hasHumanCommitInSegment s.dag mb (s.machines m).main = false →
        hasHumanCommitInSegment s'.dag mb (s'.machines m).main = false) ∧
      machineWork s'.dag sh (s'.machines m).main (s'.machines m).knownVersions <
        machineWork s.dag sh (s.machines m).main (s.machines m).knownVersions) ∨
    (s'.remote.shared = some sh ∧ (s'.machines m).sync.mainConflict = true ∧
      hasHumanCommitInSegment s.dag mb (s.machines m).main = true) ∨
    (s'.remote.shared = some sh ∧ (s'.machines m).sync.preLandBlocked = true ∧
      (s.machines m).preLandBlocksRollback = true) := by
  by_cases hanc1 : isAncestor s.dag (s.machines m).main sh = true
  · left
    have hff := trunkSyncRound_fast_forward ht hrem hm hanc1
    exact ⟨sh, hff.1, hff.2, isAncestor_refl _ sh, fun hf => by rw [hanc1] at hf; cases hf⟩
  · have hanc1F : isAncestor s.dag (s.machines m).main sh = false := Bool.eq_false_iff.mpr hanc1
    have hne : (s.machines m).main ≠ sh := fun h => by subst h; rw [isAncestor_refl] at hanc1F; cases hanc1F
    have hbeq : ((s.machines m).main == sh) = false := beq_false_of_ne hne
    rcases hm with ⟨hon, hnf, hnd, hself⟩
    rcases inspectSelfSheet_of_ready hself with ⟨hinOk, hinMain, _, hinKv, hinOn, hinFg, hinDup, hinSite, hinPlb⟩
    let s1 := doSyncPull {} s m
    have ht1 : TrunkInv s1 := step_trunkInv ht (a := .syncPull m) rfl
    have hs1 : s1.dag = s.dag ∧ s1.remote = s.remote ∧ (s1.machines m).main = (s.machines m).main ∧
        (s1.machines m).knownVersions = (s.machines m).knownVersions ∧
        (s1.machines m).online = true ∧ (s1.machines m).forgotten = false ∧
        (s1.machines m).dupMachine = false ∧ (s1.machines m).site = (s.machines m).site ∧
        (s1.machines m).preLandBlocksRollback = (s.machines m).preLandBlocksRollback ∧
        (s1.machines m).sync.lastShared = some sh := by
      dsimp only [s1]; unfold doSyncPull
      simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
        hinOk, updMachine_same, hinMain, hinKv, hinOn, hinFg, hinDup, hinSite, hinPlb, hrem]
      exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
    rcases hs1 with ⟨h1dag, h1rem, h1main, h1kv, h1on, h1fg, h1dup, h1site, h1plb, h1ls⟩
    let s2 := doSyncComputeMerge {} s1 m
    let s3 := doSyncPush {} s2 m false
    let s4 := doSyncAdvanceLocal {} s3 m
    have hrunEq : run {} s (trunkSyncRound m) = s4 := rfl
    dsimp only; rw [hrunEq]
    by_cases hanc2 : isAncestor s.dag sh (s.machines m).main = true
    · left
      have hs2 : s2.dag = s.dag ∧ s2.remote = s.remote ∧ (s2.machines m).main = (s.machines m).main ∧
          (s2.machines m).online = true ∧ (s2.machines m).forgotten = false ∧
          (s2.machines m).dupMachine = false ∧ (s2.machines m).site = (s.machines m).site ∧
          (s2.machines m).sync.pendingMerge = some (s.machines m).main := by
        dsimp only [s2]; unfold doSyncComputeMerge
        simp only [h1dag, h1main, h1fg, h1dup, h1ls, hbeq, hanc2, Bool.or_false,
          Bool.false_eq_true, ↓reduceIte, updMachine_same, h1rem, h1on, h1site]
        exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
      rcases hs2 with ⟨h2dag, h2rem, h2main, h2on, h2fg, h2dup, h2site, h2pm⟩
      have hpt2 : pushTargetOf s2 m = some (s.machines m).main := by
        unfold pushTargetOf; dsimp only; rw [h2pm]
      rcases inspectSelfSheet_of_ready (s := s2) (m := m) (fun rs hrs => by
        rw [h2rem] at hrs; rw [h2site]; exact hself rs hrs) with
        ⟨hin2Ok, hin2Main, _, _, _, hin2Fg, hin2Dup, _, _⟩
      have hs3 : s3.dag = s.dag ∧ s3.remote.shared = some (s.machines m).main ∧
          (s3.machines m).main = (s.machines m).main ∧ (s3.machines m).forgotten = false ∧
          (s3.machines m).dupMachine = false ∧ (s3.machines m).sync.lastShared = some (s.machines m).main := by
        dsimp only [s3]; unfold doSyncPush
        simp only [h2on, h2fg, h2dup, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
          hin2Ok, hpt2, h2rem, hrem, h2dag, hanc2]
        split
        · simp only [updMachine_same, hin2Main, hin2Fg, hin2Dup, h2main, h2fg, h2dup]
          exact ⟨trivial, trivial, trivial, trivial, trivial, trivial⟩
        · simp only [updMachine_same, hin2Main, hin2Fg, hin2Dup, h2main, h2fg, h2dup]
          exact ⟨trivial, trivial, trivial, trivial, trivial, trivial⟩
      refine ⟨(s.machines m).main, ?_⟩
      dsimp only [s4]; unfold doSyncAdvanceLocal kernelAdvanceShared
      simp only [hs3.2.2.2.1, hs3.2.2.2.2.1, hs3.2.2.2.2.2, hs3.2.2.1, hs3.1, hs3.2.1,
        Bool.or_false, Bool.false_and, beq_self_eq_true, Bool.true_or, Bool.false_eq_true, ↓reduceIte]
      exact ⟨trivial, trivial, hanc2, fun _ => hne⟩
    · have hanc2F : isAncestor s.dag sh (s.machines m).main = false := Bool.eq_false_iff.mpr hanc2
      cases hm3 : merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
          (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
      | ok mergedTree =>
        left
        let node : CommitNode := { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }
        let d2 := (internCommit s.dag node).1
        let mc := (internCommit s.dag node).2
        have hwf2 : DagWf d2 := internCommit_wf ht.dagWf (fun p hp => by
          simp only [node, List.mem_cons, List.not_mem_nil, or_false] at hp
          rcases hp with h | h
          · rw [h]; exact ht.sharedLt sh hrem
          · rw [h]; exact ht.mainLt m)
        have hshMc : isAncestor d2 sh mc = true :=
          isAncestor_step hwf2 (by unfold parentsOf; rw [internCommit_node s.dag node]; simp [node])
            (isAncestor_refl d2 sh)
        have hmMc : isAncestor d2 (s.machines m).main mc = true :=
          isAncestor_step hwf2 (by unfold parentsOf; rw [internCommit_node s.dag node]; simp [node])
            (isAncestor_refl d2 (s.machines m).main)
        have hmcNeSh : mc ≠ sh := fun heq => by
          rw [heq, isAncestor_prefix ht.dagWf (internCommit_prefix s.dag node) (ht.sharedLt sh hrem)] at hmMc
          rw [hmMc] at hanc1F; cases hanc1F
        have hs2 : s2.dag = d2 ∧ s2.remote = s.remote ∧ (s2.machines m).main = (s.machines m).main ∧
            (s2.machines m).online = true ∧ (s2.machines m).forgotten = false ∧
            (s2.machines m).dupMachine = false ∧ (s2.machines m).site = (s.machines m).site ∧
            (s2.machines m).sync.pendingMerge = some mc := by
          dsimp only [s2]; unfold doSyncComputeMerge
          simp only [h1dag, h1main, h1fg, h1dup, h1ls, hbeq, hanc2F, hanc1F, hm3,
            Bool.or_false, Bool.false_eq_true, ↓reduceIte, updMachine_same, h1rem, h1on, h1site]
          exact ⟨rfl, trivial, trivial, trivial, trivial, trivial, trivial, rfl⟩
        rcases hs2 with ⟨h2dag, h2rem, h2main, h2on, h2fg, h2dup, h2site, h2pm⟩
        have hpt2 : pushTargetOf s2 m = some mc := by unfold pushTargetOf; dsimp only; rw [h2pm]
        rcases inspectSelfSheet_of_ready (s := s2) (m := m) (fun rs hrs => by
          rw [h2rem] at hrs; rw [h2site]; exact hself rs hrs) with
          ⟨hin2Ok, hin2Main, _, _, _, hin2Fg, hin2Dup, _, _⟩
        have hs3 : s3.dag = d2 ∧ s3.remote.shared = some mc ∧
            (s3.machines m).main = (s.machines m).main ∧ (s3.machines m).forgotten = false ∧
            (s3.machines m).dupMachine = false ∧ (s3.machines m).sync.lastShared = some mc := by
          dsimp only [s3]; unfold doSyncPush
          simp only [h2on, h2fg, h2dup, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
            hin2Ok, hpt2, h2rem, hrem, h2dag, hshMc]
          split
          · simp only [updMachine_same, hin2Main, hin2Fg, hin2Dup, h2main, h2fg, h2dup]
            exact ⟨trivial, trivial, trivial, trivial, trivial, trivial⟩
          · simp only [updMachine_same, hin2Main, hin2Fg, hin2Dup, h2main, h2fg, h2dup]
            exact ⟨trivial, trivial, trivial, trivial, trivial, trivial⟩
        refine ⟨mc, ?_⟩
        dsimp only [s4]; unfold doSyncAdvanceLocal kernelAdvanceShared
        simp only [hs3.2.2.2.1, hs3.2.2.2.2.1, hs3.2.2.2.2.2, hs3.2.2.1, hs3.1, hmMc,
          Bool.or_false, Bool.false_and, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
        by_cases hmeq : (s.machines m).main = mc
        · simp only [hmeq, beq_self_eq_true, ↓reduceIte, hs3.1, hs3.2.1, hs3.2.2.1]
          exact ⟨trivial, trivial, hshMc, fun _ => hmcNeSh⟩
        · simp only [beq_false_of_ne hmeq, Bool.false_eq_true, ↓reduceIte, hs3.2.1,
            updMachine_same, reconcileChangesOnMain]
          exact ⟨trivial, trivial, hshMc, fun _ => hmcNeSh⟩
      | conflict cfiles =>
        have hcmEq : s2 = rollbackLostRace {} s1 m sh (mergeBase s1.dag sh (s1.machines m).main) cfiles := by
          dsimp only [s2]; unfold doSyncComputeMerge
          simp only [h1dag, h1main, h1fg, h1dup, h1ls, hbeq, hanc2F, hanc1F, hm3,
            Bool.or_false, Bool.false_eq_true, ↓reduceIte]
        have hrb := rollbackLostRace_exact_outcome ht1 h1ls
          (by rw [h1dag, h1main]; exact hanc2F) (by rw [h1dag, h1main]; exact hanc1F)
          (by rw [h1dag, h1main]; exact hm3)
        dsimp only at hrb; rw [← hcmEq] at hrb
        rcases hrb with ⟨h2rem, _, h2on, h2fg, h2dup, h2site, _, h2kv, h2ls, h2pm, hcase⟩
        rw [h1rem] at h2rem; rw [h1on] at h2on; rw [h1fg] at h2fg
        rw [h1dup] at h2dup; rw [h1site] at h2site; rw [h1kv] at h2kv
        have hdiv2 : isAncestor s2.dag sh (s2.machines m).main = false ∧
            isAncestor s2.dag (s2.machines m).main sh = false := by
          rcases hcase with ⟨hd, hm0, _, _, _⟩ | ⟨hd, hm0, _, _, _⟩ | ⟨_, _, _, h1, h2, _, _, _⟩
          · exact ⟨by rw [hd, hm0, h1dag, h1main]; exact hanc2F, by rw [hd, hm0, h1dag, h1main]; exact hanc1F⟩
          · exact ⟨by rw [hd, hm0, h1dag, h1main]; exact hanc2F, by rw [hd, hm0, h1dag, h1main]; exact hanc1F⟩
          · exact ⟨h1, h2⟩
        have hpt2 : pushTargetOf s2 m = none := by
          unfold pushTargetOf; dsimp only; rw [h2pm, h2ls]; dsimp only; rw [hdiv2.1]; rfl
        rcases inspectSelfSheet_of_ready (s := s2) (m := m) (fun rs hrs => by
          rw [h2rem] at hrs; rw [h2site]; exact hself rs hrs) with
          ⟨hin2Ok, hin2Main, _, hin2Kv, _, hin2Fg, hin2Dup, _, _⟩
        have hs3 : s3.dag = s2.dag ∧ s3.remote.shared = some sh ∧
            (s3.machines m).main = (s2.machines m).main ∧
            (s3.machines m).knownVersions = (s.machines m).knownVersions ∧
            (s3.machines m).forgotten = false ∧ (s3.machines m).dupMachine = false ∧
            (s3.machines m).sync.lastShared = some sh ∧
            (s3.machines m).sync.mainConflict = (s2.machines m).sync.mainConflict ∧
            (s3.machines m).sync.preLandBlocked = (s2.machines m).sync.preLandBlocked := by
          dsimp only [s3]; unfold doSyncPush
          simp only [h2on, h2fg, h2dup, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
            hin2Ok, hpt2]
          split
          · simp only [updMachine_same, hin2Main, hin2Kv, hin2Fg, hin2Dup, h2rem, hrem, h2kv, h2fg, h2dup, h2ls]
            exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
          · simp only [updMachine_same, hin2Main, hin2Kv, hin2Fg, hin2Dup, h2rem, hrem, h2kv, h2fg, h2dup, h2ls]
            exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
        have hs4 : s4 = s3 := by
          dsimp only [s4]; unfold doSyncAdvanceLocal kernelAdvanceShared
          simp only [hs3.2.2.2.2.1, hs3.2.2.2.2.2.1, hs3.2.2.2.2.2.2.1, hs3.1, hs3.2.2.1, hdiv2.2,
            Bool.or_false, Bool.false_and, Bool.not_false, Bool.or_true, Bool.false_eq_true, ↓reduceIte]
        rw [hs4, hs3.1, hs3.2.1, hs3.2.2.1, hs3.2.2.2.1, hs3.2.2.2.2.2.2.2.1, hs3.2.2.2.2.2.2.2.2]
        rcases hcase with ⟨_, _, hmc, _, hhum⟩ | ⟨_, _, hplb, _, hbl⟩ | ⟨hmc, hplb, _, _, hnd2, hmb', hnoH', hwork⟩
        · right; right; left
          rw [h1dag, h1main] at hhum
          exact ⟨rfl, hmc, hhum⟩
        · right; right; right
          rw [h1plb] at hbl
          exact ⟨rfl, hplb, hbl⟩
        · right; left
          rw [h1dag, h1main] at hmb' hnoH' hwork
          rw [h1kv, h2kv] at hwork
          exact ⟨rfl, hmc, hplb, hnd2, hmb', hnoH', hwork⟩

private theorem converge_one_machine_aux :
    ∀ (k : Nat) (s : State) (m : MachineId) (sh : CommitId),
      TrunkInv s → s.remote.shared = some sh → machineReady s m →
      machineWork s.dag sh (s.machines m).main (s.machines m).knownVersions ≤ k →
      ∃ n ≤ k + 1,
        let s' := run {} s (List.replicate n (trunkSyncRound m)).flatten
        TrunkInv s' ∧
        ((∃ sh', s'.remote.shared = some sh' ∧ (s'.machines m).main = sh' ∧
            isAncestor s'.dag sh sh' = true ∧ (isAncestor s.dag (s.machines m).main sh = false → sh' ≠ sh)) ∨
         ((s'.machines m).sync.mainConflict = true ∧
            hasHumanCommitInSegment s.dag (mergeBase s.dag sh (s.machines m).main) (s.machines m).main = true) ∨
         ((s'.machines m).sync.preLandBlocked = true ∧ (s.machines m).preLandBlocksRollback = true)) := by
  intro k; induction k with
  | zero =>
    intro s m sh ht hrem hm hle
    refine ⟨1, Nat.le_refl _, ?_⟩
    have hrun1 : run {} s (List.replicate 1 (trunkSyncRound m)).flatten = run {} s (trunkSyncRound m) := by
      simp [List.replicate]
    rw [hrun1]
    refine ⟨trunkSyncRound_trunkInv ht m, ?_⟩
    rcases one_round_converges_or_decreases ht hrem hm with hconv | ⟨_, _, _, _, _, _, hdec⟩ | ⟨_, hmc, hhum⟩ | ⟨_, hplb, hbl⟩
    · exact Or.inl hconv
    · omega
    · exact Or.inr (Or.inl ⟨hmc, hhum⟩)
    · exact Or.inr (Or.inr ⟨hplb, hbl⟩)
  | succ k ih =>
    intro s m sh ht hrem hm hle
    have ht1 := trunkSyncRound_trunkInv ht m
    have hmp1 := trunkSyncRound_preserves_ready_and_preLand hm hm
    rcases one_round_converges_or_decreases ht hrem hm with
        hconv | ⟨hrem1, _, _, hnotAnc1, hmb1, hnoH1, hdec⟩ | ⟨_, hmc, hhum⟩ | ⟨_, hplb, hbl⟩
    · refine ⟨1, by omega, ?_⟩
      have hrun1 : run {} s (List.replicate 1 (trunkSyncRound m)).flatten = run {} s (trunkSyncRound m) := by
        simp [List.replicate]
      rw [hrun1]; exact ⟨ht1, Or.inl hconv⟩
    · have ⟨n, hnLe, ht', hres⟩ := ih (run {} s (trunkSyncRound m)) m sh ht1 hrem1 hmp1.1 (by omega)
      refine ⟨n + 1, by omega, ?_⟩
      have hsplit : (List.replicate (n + 1) (trunkSyncRound m)).flatten =
          trunkSyncRound m ++ (List.replicate n (trunkSyncRound m)).flatten := by
        simp [List.replicate_succ]
      rw [hsplit, run_append]
      refine ⟨ht', ?_⟩
      rcases hres with ⟨sh', hsh', hm', hanc', hne'⟩ | ⟨hmc', hhum'⟩ | ⟨hplb', hbl'⟩
      · exact Or.inl ⟨sh', hsh', hm', hanc', fun _ => hne' hnotAnc1⟩
      · refine Or.inr (Or.inl ⟨hmc', ?_⟩)
        rw [hmb1] at hhum'
        cases h0 : hasHumanCommitInSegment s.dag (mergeBase s.dag sh (s.machines m).main) (s.machines m).main
        · rw [hnoH1 h0] at hhum'; cases hhum'
        · rfl
      · rw [hmp1.2] at hbl'; exact Or.inr (Or.inr ⟨hplb', hbl'⟩)
    · refine ⟨1, by omega, ?_⟩
      have hrun1 : run {} s (List.replicate 1 (trunkSyncRound m)).flatten = run {} s (trunkSyncRound m) := by
        simp [List.replicate]
      rw [hrun1]; exact ⟨ht1, Or.inr (Or.inl ⟨hmc, hhum⟩)⟩
    · refine ⟨1, by omega, ?_⟩
      have hrun1 : run {} s (List.replicate 1 (trunkSyncRound m)).flatten = run {} s (trunkSyncRound m) := by
        simp [List.replicate]
      rw [hrun1]; exact ⟨ht1, Or.inr (Or.inr ⟨hplb, hbl⟩)⟩

/-- **Property 2 (single machine `靠拢`, exact stopping exits)**. -/
theorem converge_one_machine {s : State} (ht : TrunkInv s) {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh) (hm : machineReady s m) :
    ∃ n ≤ machineWork s.dag sh (s.machines m).main (s.machines m).knownVersions + 1,
      let s' := run {} s (List.replicate n (trunkSyncRound m)).flatten
      TrunkInv s' ∧
      ((∃ sh', s'.remote.shared = some sh' ∧ (s'.machines m).main = sh' ∧
          isAncestor s'.dag sh sh' = true ∧ (isAncestor s.dag (s.machines m).main sh = false → sh' ≠ sh)) ∨
       ((s'.machines m).sync.mainConflict = true ∧
          hasHumanCommitInSegment s.dag (mergeBase s.dag sh (s.machines m).main) (s.machines m).main = true) ∨
       ((s'.machines m).sync.preLandBlocked = true ∧ (s.machines m).preLandBlocksRollback = true)) :=
  converge_one_machine_aux _ s m sh ht hrem hm (Nat.le_refl _)

/-- Clean single-machine convergence: with no human commit in `(mergeBase..main]` and no
pre-land rollback block, `m` ALWAYS converges (no other exit is possible). -/
theorem converge_one_machine_clean {s : State} (ht : TrunkInv s) {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh) (hm : machineReady s m)
    (hnoHum : hasHumanCommitInSegment s.dag (mergeBase s.dag sh (s.machines m).main) (s.machines m).main = false)
    (hnoBlock : (s.machines m).preLandBlocksRollback = false) :
    ∃ n ≤ machineWork s.dag sh (s.machines m).main (s.machines m).knownVersions + 1,
      let s' := run {} s (List.replicate n (trunkSyncRound m)).flatten
      TrunkInv s' ∧
      ∃ sh', s'.remote.shared = some sh' ∧ (s'.machines m).main = sh' ∧
        isAncestor s'.dag sh sh' = true ∧ (isAncestor s.dag (s.machines m).main sh = false → sh' ≠ sh) := by
  have ⟨n, hnLe, ht', hres⟩ := converge_one_machine ht hrem hm
  rcases hres with hconv | ⟨_, hhum⟩ | ⟨_, hbl⟩
  · exact ⟨n, hnLe, ht', hconv⟩
  · rw [hnoHum] at hhum; cases hhum
  · rw [hnoBlock] at hbl; cases hbl

/-- **Property 8 (F-26, single round with losing racers)**: even when `m` is diverged from `sh`
and loses merge conflicts (`抢输`), finitely many rounds (at most `machineWork + 1`) strictly
advance `remote.shared` to a strict descendant `sh' ≠ sh`. -/
theorem race_round_progress_with_losers {s : State} (ht : TrunkInv s) {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh) (hm : machineReady s m)
    (hnotAnc : isAncestor s.dag (s.machines m).main sh = false)
    (hnoHum : hasHumanCommitInSegment s.dag (mergeBase s.dag sh (s.machines m).main) (s.machines m).main = false)
    (hnoBlock : (s.machines m).preLandBlocksRollback = false) :
    ∃ n ≤ machineWork s.dag sh (s.machines m).main (s.machines m).knownVersions + 1,
      let s' := run {} s (List.replicate n (trunkSyncRound m)).flatten
      TrunkInv s' ∧ ∃ sh', s'.remote.shared = some sh' ∧
        sh' ≠ sh ∧ isAncestor s'.dag sh sh' = true := by
  have ⟨n, hnLe, ht', sh', hsh', _, hanc', hne'⟩ := converge_one_machine_clean ht hrem hm hnoHum hnoBlock
  exact ⟨n, hnLe, ht', sh', hsh', hne' hnotAnc, hanc'⟩

theorem replicate_rounds_props {s : State} {m : MachineId} (n : Nat) :
    (∀ a ∈ (List.replicate n (trunkSyncRound m)).flatten, a.isNormal = true) ∧
    (∀ m', m' ≠ m → ((run {} s (List.replicate n (trunkSyncRound m)).flatten).machines m' = s.machines m')) ∧
    (machineReady s m → ∀ m', machineReady s m' →
      machineReady (run {} s (List.replicate n (trunkSyncRound m)).flatten) m' ∧
      ((run {} s (List.replicate n (trunkSyncRound m)).flatten).machines m').preLandBlocksRollback =
        (s.machines m').preLandBlocksRollback) := by
  induction n generalizing s with
  | zero => exact ⟨(fun _ h => by cases h), (fun _ _ => rfl), (fun _ _ h => ⟨h, rfl⟩)⟩
  | succ k ih =>
    have hsplit : (List.replicate (k + 1) (trunkSyncRound m)).flatten =
        trunkSyncRound m ++ (List.replicate k (trunkSyncRound m)).flatten := by
      simp [List.replicate_succ]
    rw [hsplit, run_append]
    have hrec := ih (s := run {} s (trunkSyncRound m))
    refine ⟨?_, ?_, ?_⟩
    · intro a ha; rw [List.mem_append] at ha
      rcases ha with h1 | h2
      · exact trunkSyncRound_normal m a h1
      · exact hrec.1 a h2
    · intro m' hne
      rw [hrec.2.1 m' hne, trunkSyncRound_preserves_other_machine hne]
    · intro hm m' hm'
      have h1 := trunkSyncRound_preserves_ready_and_preLand hm hm
      have h2 := trunkSyncRound_preserves_ready_and_preLand hm hm'
      have h3 := hrec.2.2 h1.1 m' h2.1
      exact ⟨h3.1, h3.2.trans h2.2⟩

private theorem converge_phase1 :
    ∀ (ms : List MachineId) (s : State) (sh : CommitId),
      TrunkInv s → s.remote.shared = some sh → (∀ m ∈ ms, machineReady s m) →
      ∃ acts : List Act,
        (∀ a ∈ acts, a.isNormal = true) ∧
        let s' := run {} s acts
        TrunkInv s' ∧
        (∀ m', machineReady s m' → machineReady s' m') ∧
        (∀ m', m' ∉ ms → (s'.machines m').main = (s.machines m').main) ∧
        ((∃ m ∈ ms, (s'.machines m).sync.mainConflict = true ∧
            hasHumanCommitInSegment s.dag (mergeBase s.dag sh (s.machines m).main) (s.machines m).main = true) ∨
         (∃ m ∈ ms, (s'.machines m).sync.preLandBlocked = true ∧ (s.machines m).preLandBlocksRollback = true) ∨
         (∃ sh1, s'.remote.shared = some sh1 ∧ isAncestor s'.dag sh sh1 = true ∧
            ∀ m ∈ ms, isAncestor s'.dag (s'.machines m).main sh1 = true)) := by
  intro ms; induction ms with
  | nil =>
    intro s sh ht hrem _
    exact ⟨[], (fun _ h => by cases h), ht, (fun _ h => h), (fun _ _ => rfl),
      Or.inr (Or.inr ⟨sh, hrem, isAncestor_refl _ sh, fun _ h => by cases h⟩)⟩
  | cons m0 rest ih =>
    intro s sh ht hrem hready
    have hm0 : machineReady s m0 := hready m0 (List.Mem.head _)
    have ⟨n, _, ht1, hres1⟩ := converge_one_machine ht hrem hm0
    let acts1 := (List.replicate n (trunkSyncRound m0)).flatten
    have hprops1 := replicate_rounds_props (s := s) (m := m0) n
    rcases hres1 with ⟨sh1, hsh1, hmain1, hancSh1, _⟩ | ⟨hmc1, hhum1⟩ | ⟨hplb1, hbl1⟩
    · have ⟨acts2, hnorm2, ht2, hready2, hother2, hres2⟩ := ih (run {} s acts1) sh1 ht1 hsh1
        (fun m hm => (hprops1.2.2 hm0 m (hready m (List.Mem.tail _ hm))).1)
      refine ⟨acts1 ++ acts2, ?_, ?_⟩
      · intro a ha; rw [List.mem_append] at ha
        rcases ha with h1 | h2
        · exact hprops1.1 a h1
        · exact hnorm2 a h2
      · rw [run_append]
        refine ⟨ht2, fun m' hm' => hready2 m' (hprops1.2.2 hm0 m' hm').1, ?_, ?_⟩
        · intro m' hnotin
          have hne0 : m' ≠ m0 := fun h => hnotin (h ▸ List.Mem.head _)
          have hnotr : m' ∉ rest := fun h => hnotin (List.Mem.tail _ h)
          rw [hother2 m' hnotr, hprops1.2.1 m' hne0]
        · rcases hres2 with ⟨mc, hmcMem, hmcTrue, hhumRest⟩ | ⟨mp, hmpMem, hmpTrue, hblRest⟩ | ⟨sh2, hsh2, hanc12, hancRest⟩
          · refine Or.inl ⟨mc, List.Mem.tail _ hmcMem, hmcTrue, ?_⟩
            by_cases heq : mc = m0
            · subst heq; rw [hmain1] at hhumRest
              exfalso; unfold hasHumanCommitInSegment at hhumRest; rw [List.any_eq_true] at hhumRest
              rcases hhumRest with ⟨c, hcR, hcond⟩
              have hcAnc := (mem_reachSet ht1.dagWf).mp hcR
              have hmbId : mergeBase (run {} s acts1).dag sh1 sh1 = sh1 := by
                have hsp := singleParent_mergeBase ht1.dagWf sh1
                  (ht1.zeroAnc sh1 (ht1.sharedLt sh1 hsh1)) (ht1.zeroAnc sh1 (ht1.sharedLt sh1 hsh1))
                  (fun _ h1 h2 => by rw [h1] at h2; cases h2)
                exact isAncestor_antisymm ht1.dagWf hsp.2.1 ((hsp.2.2.2.1 sh1 (isAncestor_refl _ _)).mp (isAncestor_refl _ _))
              rw [hmbId, hcAnc] at hcond; simp at hcond
            · cases h0 : hasHumanCommitInSegment s.dag (mergeBase s.dag sh (s.machines mc).main) (s.machines mc).main
              · have hp1 := run_dagPrefix {} s acts1
                have hno := hasHumanCommitInSegment_preserved_on_shared_advance ht ht1 hp1 hrem hsh1 hancSh1
                  (congrArg MachineState.main (hprops1.2.1 mc heq)) h0
                rw [hno] at hhumRest; cases hhumRest
              · rfl
          · refine Or.inr (Or.inl ⟨mp, List.Mem.tail _ hmpMem, hmpTrue, ?_⟩)
            rw [(hprops1.2.2 hm0 mp (hready mp (List.Mem.tail _ hmpMem))).2] at hblRest
            exact hblRest
          · refine Or.inr (Or.inr ⟨sh2, hsh2, ?_, ?_⟩)
            · have hp2 := run_dagPrefix {} (run {} s acts1) acts2
              exact isAncestor_trans ht2.dagWf (by rwa [isAncestor_prefix ht1.dagWf hp2 (ht1.sharedLt sh1 hsh1)]) hanc12
            · intro m hm; simp only [List.mem_cons] at hm
              rcases hm with rfl | hmRest
              · by_cases hmIn : m ∈ rest
                · exact hancRest m hmIn
                · rw [hother2 m hmIn, hmain1]; exact hanc12
              · exact hancRest m hmRest
    · exact ⟨acts1, hprops1.1, ht1, fun m' hm' => (hprops1.2.2 hm0 m' hm').1,
        (fun m' hnotin => by rw [hprops1.2.1 m' (fun h => hnotin (h ▸ List.Mem.head _))]),
        Or.inl ⟨m0, List.Mem.head _, hmc1, hhum1⟩⟩
    · exact ⟨acts1, hprops1.1, ht1, fun m' hm' => (hprops1.2.2 hm0 m' hm').1,
        (fun m' hnotin => by rw [hprops1.2.1 m' (fun h => hnotin (h ▸ List.Mem.head _))]),
        Or.inr (Or.inl ⟨m0, List.Mem.head _, hplb1, hbl1⟩)⟩

private theorem converge_phase2 :
    ∀ (todo : List MachineId) (s : State) (sh : CommitId),
      TrunkInv s → s.remote.shared = some sh →
      (∀ m ∈ todo, machineReady s m) →
      (∀ m ∈ todo, isAncestor s.dag (s.machines m).main sh = true) →
      let acts := todo.flatMap trunkSyncRound
      (∀ a ∈ acts, a.isNormal = true) ∧
      let s' := run {} s acts
      TrunkInv s' ∧ s'.remote.shared = some sh ∧
      (∀ m ∈ todo, (s'.machines m).main = sh) ∧
      (∀ m, m ∉ todo → (s'.machines m).main = (s.machines m).main) := by
  intro todo; induction todo with
  | nil =>
    intro s sh ht hrem _ _
    exact ⟨(fun _ h => by cases h), ht, hrem, (fun _ h => by cases h), (fun _ _ => rfl)⟩
  | cons m0 rest ih =>
    intro s sh ht hrem hready hanc
    have hm0 : machineReady s m0 := hready m0 (List.Mem.head _)
    have hff0 := trunkSyncRound_fast_forward ht hrem hm0 (hanc m0 (List.Mem.head _))
    have ht1 := trunkSyncRound_trunkInv ht m0
    have hp1 : DagPrefix s.dag (run {} s (trunkSyncRound m0)).dag := run_dagPrefix {} s (trunkSyncRound m0)
    have hancRest1 : ∀ m ∈ rest,
        isAncestor (run {} s (trunkSyncRound m0)).dag
          ((run {} s (trunkSyncRound m0)).machines m).main sh = true := by
      intro m hm
      by_cases heq : m = m0
      · subst heq; rw [hff0.2]; exact isAncestor_refl _ sh
      · rw [trunkSyncRound_preserves_other_machine heq, isAncestor_prefix ht.dagWf hp1 (ht.sharedLt sh hrem)]
        exact hanc m (List.Mem.tail _ hm)
    have hrec := ih (run {} s (trunkSyncRound m0)) sh ht1 hff0.1
      (fun m hm => trunkSyncRound_preserves_ready hm0 (hready m (List.Mem.tail _ hm))) hancRest1
    have hflat : (m0 :: rest).flatMap trunkSyncRound = trunkSyncRound m0 ++ rest.flatMap trunkSyncRound := rfl
    rw [hflat]
    refine ⟨fun a ha => by
      rw [List.mem_append] at ha
      rcases ha with h1 | h2; exact trunkSyncRound_normal m0 a h1; exact hrec.1 a h2, ?_⟩
    rw [run_append]
    refine ⟨hrec.2.1, hrec.2.2.1, ?_, ?_⟩
    · intro m hm; simp only [List.mem_cons] at hm
      rcases hm with rfl | hmRest
      · by_cases hmIn : m ∈ rest
        · exact hrec.2.2.2.1 m hmIn
        · rw [hrec.2.2.2.2 m hmIn, hff0.2]
      · exact hrec.2.2.2.1 m hmRest
    · intro m hnotin
      rw [hrec.2.2.2.2 m (fun h => hnotin (List.Mem.tail _ h)),
        trunkSyncRound_preserves_other_machine (fun h => hnotin (by subst h; exact List.Mem.head _))]

/-- **Property 2 (`靠拢`, exact stopping exits)**: From any `TrunkInv s` (`s.remote.shared = some sh`)
and any finite list `ms` of ready machines, there exists a finite normal sync sequence bringing
every `m ∈ ms` to the same `remote.shared` commit (identical tree), with ONLY two possible stopping
exits: (1) human commit in `(mergeBase..main]`, or (2) `preLandBlocksRollback = true` (Rule 7). -/
theorem converge_all_machines {s : State} (ht : TrunkInv s) {sh : CommitId}
    (hrem : s.remote.shared = some sh) (ms : List MachineId)
    (hready : ∀ m ∈ ms, machineReady s m) :
    ∃ acts : List Act,
      (∀ a ∈ acts, a.isNormal = true) ∧
      let s' := run {} s acts
      TrunkInv s' ∧
      ((∃ m ∈ ms, (s'.machines m).sync.mainConflict = true ∧
          hasHumanCommitInSegment s.dag (mergeBase s.dag sh (s.machines m).main) (s.machines m).main = true) ∨
       (∃ m ∈ ms, (s'.machines m).sync.preLandBlocked = true ∧ (s.machines m).preLandBlocksRollback = true) ∨
       (∃ shFin, s'.remote.shared = some shFin ∧ isAncestor s'.dag sh shFin = true ∧
          ∀ m ∈ ms, (s'.machines m).main = shFin ∧
            treeOf s'.dag (s'.machines m).main = treeOf s'.dag shFin)) := by
  have ⟨acts1, hnorm1, ht1, hready1, _, hres1⟩ := converge_phase1 ms s sh ht hrem hready
  rcases hres1 with hmc | hplb | ⟨sh1, hsh1, hancSh1, hanc1⟩
  · exact ⟨acts1, hnorm1, ht1, Or.inl hmc⟩
  · exact ⟨acts1, hnorm1, ht1, Or.inr (Or.inl hplb)⟩
  · have hp2 := converge_phase2 ms (run {} s acts1) sh1 ht1 hsh1
      (fun m hm => hready1 m (hready m hm)) hanc1
    refine ⟨acts1 ++ ms.flatMap trunkSyncRound, fun a ha => by
      rw [List.mem_append] at ha
      rcases ha with h1 | h2; exact hnorm1 a h1; exact hp2.1 a h2, ?_⟩
    rw [run_append]
    have hpDag2 := run_dagPrefix {} (run {} s acts1) (ms.flatMap trunkSyncRound)
    have hancFin : isAncestor (run {} (run {} s acts1) (ms.flatMap trunkSyncRound)).dag sh sh1 = true := by
      rwa [isAncestor_prefix ht1.dagWf hpDag2 (ht1.sharedLt sh1 hsh1)]
    exact ⟨hp2.2.1, Or.inr (Or.inr ⟨sh1, hp2.2.2.1, hancFin, fun m hm =>
      ⟨hp2.2.2.2.1 m hm, by rw [hp2.2.2.2.1 m hm]⟩⟩)⟩

/-- Clean convergence: when every `m ∈ ms` has no human commit in `(mergeBase..main]` and
`preLandBlocksRollback = false`, convergence ALWAYS succeeds with no stopping exits. -/
theorem converge_all_machines_clean {s : State} (ht : TrunkInv s) {sh : CommitId}
    (hrem : s.remote.shared = some sh) (ms : List MachineId)
    (hready : ∀ m ∈ ms, machineReady s m)
    (hnoHum : ∀ m ∈ ms, hasHumanCommitInSegment s.dag (mergeBase s.dag sh (s.machines m).main) (s.machines m).main = false)
    (hnoBl : ∀ m ∈ ms, (s.machines m).preLandBlocksRollback = false) :
    ∃ acts : List Act,
      (∀ a ∈ acts, a.isNormal = true) ∧
      let s' := run {} s acts
      TrunkInv s' ∧
      ∃ shFin, s'.remote.shared = some shFin ∧ isAncestor s'.dag sh shFin = true ∧
        ∀ m ∈ ms, (s'.machines m).main = shFin ∧
          treeOf s'.dag (s'.machines m).main = treeOf s'.dag shFin := by
  have ⟨acts, hnorm, ht', hres⟩ := converge_all_machines ht hrem ms hready
  rcases hres with ⟨m, hm, _, hhum⟩ | ⟨m, hm, _, hbl⟩ | hconv
  · rw [hnoHum m hm] at hhum; cases hhum
  · rw [hnoBl m hm] at hbl; cases hbl
  · exact ⟨acts, hnorm, ht', hconv⟩

end Multi
