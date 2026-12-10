import AigitFormal.Multi.ConvergeAux

/-!
# Multi-machine protocol: Property 2 (`靠拢` — finite-round trunk convergence)

Proves:
* `one_round_converges_or_decreases`: One uninterrupted `trunkSyncRound m` from any `TrunkInv s`
  with an online, non-forgotten machine `m` either converges `m.main` to `remote.shared`,
  strictly decreases `(localOnlyLiveLandings ...).length`, or flags `mainConflict = true`
  (when blocked by a conflicting plain git commit on `m.main`).
* `converge_one_machine`: By induction on `(localOnlyLiveLandings ...).length`, finitely many
  uninterrupted `trunkSyncRound m` rounds converge `m` to `remote.shared` (unless blocked by
  `mainConflict`).
* `converge_all_machines`: For any finite list `ms` of online, non-forgotten machines, there
  exists a finite sequence of normal sync rounds bringing every `m ∈ ms` to the exact same
  `remote.shared` commit (and hence identical tree content), unless some `m ∈ ms` hits
  `mainConflict`.
-/

namespace Multi

/-- **Property 2 (single-round progress)**: From any `TrunkInv s` with `remote.shared = some sh`
and ready machine `m`, one uninterrupted `trunkSyncRound m` either converges `m` to the (possibly
advanced) shared trunk, strictly decreases `(localOnlyLiveLandings ...).length`, or sets
`mainConflict = true`. -/
theorem one_round_converges_or_decreases {s : State} (ht : TrunkInv s) {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh) (hm : machineReady s m) :
    let s' := run {} s (trunkSyncRound m)
    (∃ sh', s'.remote.shared = some sh' ∧ (s'.machines m).main = sh') ∨
    (s'.remote.shared = some sh ∧
      (localOnlyLiveLandings s'.dag sh (s'.machines m).main (s'.machines m).knownVersions).length <
        (localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions).length) ∨
    (s'.remote.shared = some sh ∧ (s'.machines m).sync.mainConflict = true) := by
  by_cases hanc1 : isAncestor s.dag (s.machines m).main sh = true
  · left; exact ⟨sh, trunkSyncRound_fast_forward ht hrem hm hanc1⟩
  · have hanc1F : isAncestor s.dag (s.machines m).main sh = false := Bool.eq_false_iff.mpr hanc1
    have hne : (s.machines m).main ≠ sh := fun h => by
      subst h; rw [isAncestor_refl] at hanc1F; cases hanc1F
    have hbeq : ((s.machines m).main == sh) = false := beq_false_of_ne hne
    rcases hm with ⟨hon, hnf, hnrf⟩
    have hnotFBeq : (findRemoteSheet s.remote.sheets m == some .forgotten) = false := beq_false_of_ne hnrf
    let s1 := doSyncPull {} s m
    have ht1 : TrunkInv s1 := step_trunkInv ht (a := .syncPull m) rfl
    have hs1_eq : s1.dag = s.dag ∧ s1.remote = s.remote ∧
        (s1.machines m).main = (s.machines m).main ∧
        (s1.machines m).knownVersions = (s.machines m).knownVersions ∧
        (s1.machines m).online = true ∧ (s1.machines m).forgotten = false ∧
        (s1.machines m).sync.lastShared = some sh := by
      change (doSyncPull {} s m).dag = s.dag ∧ (doSyncPull {} s m).remote = s.remote ∧
        ((doSyncPull {} s m).machines m).main = (s.machines m).main ∧
        ((doSyncPull {} s m).machines m).knownVersions = (s.machines m).knownVersions ∧
        ((doSyncPull {} s m).machines m).online = true ∧
        ((doSyncPull {} s m).machines m).forgotten = false ∧
        ((doSyncPull {} s m).machines m).sync.lastShared = some sh
      unfold doSyncPull; dsimp only
      simp only [hon, hnf, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hnotFBeq]
      exact ⟨trivial, trivial, by simp [updMachine_same], by simp [updMachine_same],
        by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same, hrem]⟩
    simp only [trunkSyncRound, run, List.foldl_cons, List.foldl_nil, step]
    change (∃ sh', (doSyncAdvanceLocal {} (doSyncPush {} (doSyncComputeMerge {} s1 m) m false) m).remote.shared = some sh' ∧
        ((doSyncAdvanceLocal {} (doSyncPush {} (doSyncComputeMerge {} s1 m) m false) m).machines m).main = sh') ∨
      ((doSyncAdvanceLocal {} (doSyncPush {} (doSyncComputeMerge {} s1 m) m false) m).remote.shared = some sh ∧
        (localOnlyLiveLandings (doSyncAdvanceLocal {} (doSyncPush {} (doSyncComputeMerge {} s1 m) m false) m).dag sh
          ((doSyncAdvanceLocal {} (doSyncPush {} (doSyncComputeMerge {} s1 m) m false) m).machines m).main
          ((doSyncAdvanceLocal {} (doSyncPush {} (doSyncComputeMerge {} s1 m) m false) m).machines m).knownVersions).length <
        (localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions).length) ∨
      ((doSyncAdvanceLocal {} (doSyncPush {} (doSyncComputeMerge {} s1 m) m false) m).remote.shared = some sh ∧
        ((doSyncAdvanceLocal {} (doSyncPush {} (doSyncComputeMerge {} s1 m) m false) m).machines m).sync.mainConflict = true)
    by_cases hanc2 : isAncestor s.dag sh (s.machines m).main = true
    · left
      refine ⟨(s.machines m).main, ?_⟩
      unfold doSyncComputeMerge; dsimp only
      simp only [hs1_eq.1, hs1_eq.2.2.1, hs1_eq.2.2.2.2.2.1, hs1_eq.2.2.2.2.2.2,
        hbeq, hanc2, Bool.false_eq_true, ↓reduceIte]
      unfold doSyncPush; dsimp only
      simp only [updMachine_same, hs1_eq.2.1, hs1_eq.2.2.2.2.1,
        hrem, hanc2, Bool.not_true, Bool.false_or,
        Bool.false_eq_true, ↓reduceIte, hnotFBeq]
      unfold doSyncAdvanceLocal; dsimp only
      simp only [updMachine_same, Bool.false_eq_true, ↓reduceIte, Bool.false_and]
      unfold kernelAdvanceShared; dsimp only
      simp only [updMachine_same, beq_self_eq_true, Bool.true_or, ↓reduceIte]
      exact ⟨trivial, trivial⟩
    · have hanc2F : isAncestor s.dag sh (s.machines m).main = false := Bool.eq_false_iff.mpr hanc2
      cases hm3 : merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
          (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
      | ok mergedTree =>
        left
        let node : CommitNode := { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }
        let d2 := (internCommit s.dag node).1
        let mc := (internCommit s.dag node).2
        have hwf2 : DagWf d2 := internCommit_wf ht.dagWf (by
          intro p hp; simp only [node, List.mem_cons, List.not_mem_nil, or_false] at hp
          rcases hp with h | h
          · rw [h]; exact ht.sharedLt sh hrem
          · rw [h]; exact ht.mainLt m)
        have hshMc : isAncestor d2 sh mc = true :=
          isAncestor_step hwf2 (by unfold parentsOf; rw [internCommit_node s.dag node]; simp [node])
            (isAncestor_refl d2 sh)
        have hmMc : isAncestor d2 (s.machines m).main mc = true :=
          isAncestor_step hwf2 (by unfold parentsOf; rw [internCommit_node s.dag node]; simp [node])
            (isAncestor_refl d2 (s.machines m).main)
        refine ⟨mc, ?_⟩
        unfold doSyncComputeMerge; dsimp only
        simp only [hs1_eq.1, hs1_eq.2.2.1, hs1_eq.2.2.2.2.2.1, hs1_eq.2.2.2.2.2.2,
          hbeq, hanc2F, hanc1F, hm3, Bool.false_eq_true, ↓reduceIte]
        unfold doSyncPush; dsimp only
        simp only [updMachine_same, hs1_eq.2.1, hs1_eq.2.2.2.2.1,
          hrem, hnotFBeq, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte]
        have hshMc' : isAncestor (internCommit s.dag { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }).1
            sh (internCommit s.dag { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }).2 = true := hshMc
        have hmMc' : isAncestor (internCommit s.dag { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }).1
            (s.machines m).main (internCommit s.dag { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }).2 = true := hmMc
        simp only [hshMc', ↓reduceIte]
        unfold doSyncAdvanceLocal; dsimp only
        simp only [updMachine_same, Bool.false_eq_true, ↓reduceIte, Bool.false_and]
        unfold kernelAdvanceShared; dsimp only
        simp only [updMachine_same, hmMc', Bool.not_true, Bool.or_false]
        by_cases hmeq : (s.machines m).main =
            (internCommit s.dag { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }).2
        · simp only [beq_iff_eq.mpr hmeq, ↓reduceIte]
          exact ⟨rfl, by simp only [updMachine_same]; exact hmeq⟩
        · simp only [beq_false_of_ne hmeq, Bool.false_eq_true, ↓reduceIte]
          exact ⟨rfl, by simp only [updMachine_same, reconcileChangesOnMain]; rfl⟩
      | conflict cfiles =>
        let locals := localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions
        let hitting := locals.filter fun c => listsIntersect (commitChangedFiles s.dag c) cfiles
        cases hhit : hitting.getLast? with
        | none =>
          right; right
          unfold doSyncComputeMerge; dsimp only
          simp only [hs1_eq.1, hs1_eq.2.2.1, hs1_eq.2.2.2.2.1, hs1_eq.2.2.2.2.2.1, hs1_eq.2.2.2.2.2.2,
            hs1_eq.2.2.2.1, hbeq, hanc2F, hanc1F, hm3, Bool.false_eq_true, ↓reduceIte]
          change (doSyncAdvanceLocal {} (doSyncPush {} (match hitting.getLast? with | some _ => _ | none => _) m false) m).remote.shared = some sh ∧ _
          rw [hhit]; dsimp only
          unfold doSyncPush; dsimp only
          simp only [updMachine_same, hs1_eq.2.1, hrem, hanc2F, Bool.false_and,
            hnotFBeq, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte]
          unfold doSyncAdvanceLocal; dsimp only
          simp only [updMachine_same, Bool.false_eq_true, ↓reduceIte, Bool.false_and]
          unfold kernelAdvanceShared; dsimp only
          simp only [updMachine_same, hbeq, hanc1F, Bool.not_false, Bool.or_true, ↓reduceIte]
          exact ⟨trivial, trivial⟩
        | some latestHit =>
          let s2 := revertWithBlockers {} s1 m locals (locals.length + 1) latestHit
          have hcmEq : doSyncComputeMerge {} s1 m = s2 := by
            unfold doSyncComputeMerge; dsimp only
            simp only [hs1_eq.1, hs1_eq.2.2.1, hs1_eq.2.2.2.1, hs1_eq.2.2.2.2.2.1, hs1_eq.2.2.2.2.2.2,
              hbeq, hanc2F, hanc1F, hm3, Bool.false_eq_true, ↓reduceIte]
            change (match hitting.getLast? with | some x => revertWithBlockers {} s1 m locals (locals.length + 1) x | none => _) = s2
            rw [hhit]
          rw [hcmEq]
          have hlatestMem : latestHit ∈ locals := (List.mem_filter.mp (List.mem_of_getLast? hhit)).1
          have hprog := revertWithBlockers_progress ht1 (sh := sh) (locals := locals)
            (by rw [hs1_eq.2.1]; exact hrem) hs1_eq.2.2.2.2.2.2
            (by rw [hs1_eq.1, hs1_eq.2.2.1]; exact hanc2F)
            (fun c hc => by rw [hs1_eq.1, hs1_eq.2.2.1, hs1_eq.2.2.2.1]; exact hc)
            (locals.length + 1) latestHit hlatestMem
          have hmeta2 := revertWithBlockers_self_meta (s := s1) (m := m) locals (locals.length + 1) latestHit
          have hon2 : (s2.machines m).online = true := hmeta2.1.trans hs1_eq.2.2.2.2.1
          have hnf2 : (s2.machines m).forgotten = false := hmeta2.2.1.trans hs1_eq.2.2.2.2.2.1
          have hremEq2 : s2.remote = s.remote := hmeta2.2.2.trans hs1_eq.2.1
          have hls2 : (s2.machines m).sync.lastShared = some sh := hprog.2.1
          have hpm2 : (s2.machines m).sync.pendingMerge = none := hprog.2.2.1
          have hmcOrDec : (s2.machines m).sync.mainConflict = true ∨
              (localOnlyLiveLandings s2.dag sh (s2.machines m).main (s2.machines m).knownVersions).length <
                (localOnlyLiveLandings s1.dag sh (s1.machines m).main (s1.machines m).knownVersions).length := hprog.2.2.2
          by_cases ha2 : isAncestor s2.dag sh (s2.machines m).main = true
          · left
            by_cases hmeq : (s2.machines m).main = sh
            · refine ⟨sh, ?_⟩
              unfold doSyncPush; dsimp only
              simp only [hon2, hnf2, hremEq2, hnotFBeq, hpm2, hls2, hrem, hmeq,
                bne_self_eq_false, Bool.and_false, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte]
              unfold doSyncAdvanceLocal; dsimp only
              simp only [updMachine_same, Bool.false_eq_true, ↓reduceIte, Bool.false_and]
              unfold kernelAdvanceShared; dsimp only
              simp only [updMachine_same, beq_self_eq_true, Bool.true_or, ↓reduceIte]
              exact ⟨trivial, trivial⟩
            · refine ⟨(s2.machines m).main, ?_⟩
              have hbne : ((s2.machines m).main != sh) = true := bne_iff_ne.mpr hmeq
              unfold doSyncPush; dsimp only
              simp only [hon2, hnf2, hremEq2, hnotFBeq, hpm2, hls2, hrem, ha2, hbne,
                Bool.and_true, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte]
              unfold doSyncAdvanceLocal; dsimp only
              simp only [updMachine_same, Bool.false_eq_true, ↓reduceIte, Bool.false_and]
              unfold kernelAdvanceShared; dsimp only
              simp only [updMachine_same, beq_self_eq_true, Bool.true_or, ↓reduceIte]
              exact ⟨trivial, trivial⟩
          · have ha2F : isAncestor s2.dag sh (s2.machines m).main = false := Bool.eq_false_iff.mpr ha2
            by_cases hb2 : isAncestor s2.dag (s2.machines m).main sh = true
            · left; refine ⟨sh, ?_⟩
              unfold doSyncPush; dsimp only
              simp only [hon2, hnf2, hremEq2, hnotFBeq, hpm2, hls2, hrem, ha2F,
                Bool.false_and, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte]
              unfold doSyncAdvanceLocal; dsimp only
              simp only [updMachine_same, Bool.false_eq_true, ↓reduceIte, Bool.false_and]
              unfold kernelAdvanceShared; dsimp only
              simp only [updMachine_same, hb2, Bool.not_true, Bool.or_false]
              by_cases hmeq : (s2.machines m).main = sh
              · simp only [beq_iff_eq.mpr hmeq, ↓reduceIte]; exact ⟨trivial, by simp [hmeq]⟩
              · simp only [beq_false_of_ne hmeq, Bool.false_eq_true, ↓reduceIte]
                exact ⟨trivial, by simp [reconcileChangesOnMain]⟩
            · have hb2F : isAncestor s2.dag (s2.machines m).main sh = false := Bool.eq_false_iff.mpr hb2
              have hne2 : (s2.machines m).main ≠ sh := fun h => by
                rw [h, isAncestor_refl] at hb2F; cases hb2F
              have hbeq2 : ((s2.machines m).main == sh) = false := beq_false_of_ne hne2
              have hnoChange :
                  let s4 := doSyncAdvanceLocal {} (doSyncPush {} s2 m false) m
                  s4.dag = s2.dag ∧ s4.remote.shared = some sh ∧
                  (s4.machines m).main = (s2.machines m).main ∧
                  (s4.machines m).knownVersions = (s2.machines m).knownVersions ∧
                  (s4.machines m).sync.mainConflict = (s2.machines m).sync.mainConflict := by
                unfold doSyncPush; dsimp only
                simp only [hon2, hnf2, hremEq2, hnotFBeq, hpm2, hls2, hrem, ha2F,
                  Bool.false_and, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte]
                unfold doSyncAdvanceLocal; dsimp only
                simp only [updMachine_same, Bool.false_eq_true, ↓reduceIte, Bool.false_and]
                unfold kernelAdvanceShared; dsimp only
                simp only [updMachine_same, hbeq2, hb2F, Bool.not_false, Bool.or_true, ↓reduceIte]
                exact ⟨trivial, trivial, trivial, trivial, trivial⟩
              rcases hmcOrDec with hmc | hdec
              · right; right; exact ⟨hnoChange.2.1, hnoChange.2.2.2.2.trans hmc⟩
              · right; left
                refine ⟨hnoChange.2.1, ?_⟩
                rw [hnoChange.1, hnoChange.2.2.1, hnoChange.2.2.2.1]
                rw [hs1_eq.1, hs1_eq.2.2.1, hs1_eq.2.2.2.1] at hdec
                exact hdec

/-- Auxiliary induction for `converge_one_machine` when `remote.shared = some sh`. -/
private theorem converge_one_machine_some :
    ∀ (k : Nat) (s : State) (m : MachineId) (sh : CommitId),
      TrunkInv s → s.remote.shared = some sh → machineReady s m →
      (localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions).length ≤ k →
      ∃ n : Nat,
        let s' := run {} s (List.replicate n (trunkSyncRound m)).flatten
        TrunkInv s' ∧
        ((∃ sh', s'.remote.shared = some sh' ∧ (s'.machines m).main = sh') ∨
          (s'.machines m).sync.mainConflict = true) := by
  intro k
  induction k with
  | zero =>
    intro s m sh ht hrem hm hle
    refine ⟨1, ?_⟩
    have hrun1 : run {} s (List.replicate 1 (trunkSyncRound m)).flatten = run {} s (trunkSyncRound m) := by
      simp [List.replicate]
    rw [hrun1]
    refine ⟨trunkSyncRound_trunkInv ht m, ?_⟩
    rcases one_round_converges_or_decreases ht hrem hm with hconv | ⟨_, hdec⟩ | ⟨_, hmc⟩
    · exact Or.inl hconv
    · omega
    · exact Or.inr hmc
  | succ k ih =>
    intro s m sh ht hrem hm hle
    have ht1 := trunkSyncRound_trunkInv ht m
    have hm1 := trunkSyncRound_preserves_ready hm hm
    rcases one_round_converges_or_decreases ht hrem hm with hconv | ⟨hrem1, hdec⟩ | ⟨_, hmc⟩
    · refine ⟨1, ?_⟩
      have hrun1 : run {} s (List.replicate 1 (trunkSyncRound m)).flatten = run {} s (trunkSyncRound m) := by
        simp [List.replicate]
      rw [hrun1]; exact ⟨ht1, Or.inl hconv⟩
    · have ⟨n, hn⟩ := ih (run {} s (trunkSyncRound m)) m sh ht1 hrem1 hm1 (by omega)
      refine ⟨n + 1, ?_⟩
      have hsplit : (List.replicate (n + 1) (trunkSyncRound m)).flatten =
          trunkSyncRound m ++ (List.replicate n (trunkSyncRound m)).flatten := by
        simp [List.replicate_succ]
      rw [hsplit, run_append]
      exact hn
    · refine ⟨1, ?_⟩
      have hrun1 : run {} s (List.replicate 1 (trunkSyncRound m)).flatten = run {} s (trunkSyncRound m) := by
        simp [List.replicate]
      rw [hrun1]; exact ⟨ht1, Or.inr hmc⟩

/-- **Property 2 (single machine `靠拢`)**: For any `TrunkInv s` and ready machine `m`,
finitely many uninterrupted `trunkSyncRound m` rounds either converge `m.main` to `remote.shared`
or hit `mainConflict = true`. -/
theorem converge_one_machine {s : State} (ht : TrunkInv s) {m : MachineId} (hm : machineReady s m) :
    ∃ n : Nat,
      let s' := run {} s (List.replicate n (trunkSyncRound m)).flatten
      TrunkInv s' ∧
      ((∃ sh', s'.remote.shared = some sh' ∧ (s'.machines m).main = sh') ∨
        (s'.machines m).sync.mainConflict = true) := by
  cases hrem : s.remote.shared with
  | none =>
    refine ⟨1, ?_⟩
    have hrun1 : run {} s (List.replicate 1 (trunkSyncRound m)).flatten = run {} s (trunkSyncRound m) := by
      simp [List.replicate]
    rw [hrun1]
    exact ⟨trunkSyncRound_trunkInv ht m, Or.inl ⟨(s.machines m).main, trunkSyncRound_empty_remote hrem hm⟩⟩
  | some sh =>
    exact converge_one_machine_some _ s m sh ht hrem hm (Nat.le_refl _)

private theorem replicate_rounds_props {s : State} {m : MachineId} (n : Nat) :
    (∀ a ∈ (List.replicate n (trunkSyncRound m)).flatten, a.isNormal = true) ∧
    (∀ m', m' ≠ m → ((run {} s (List.replicate n (trunkSyncRound m)).flatten).machines m' = s.machines m')) ∧
    (machineReady s m → ∀ m', machineReady s m' →
      machineReady (run {} s (List.replicate n (trunkSyncRound m)).flatten) m') := by
  induction n generalizing s with
  | zero =>
    exact ⟨(fun _ h => by cases h), (fun _ _ => rfl), (fun _ _ h => h)⟩
  | succ k ih =>
    have hsplit : (List.replicate (k + 1) (trunkSyncRound m)).flatten =
        trunkSyncRound m ++ (List.replicate k (trunkSyncRound m)).flatten := by
      simp [List.replicate_succ]
    rw [hsplit, run_append]
    have hrec := ih (s := run {} s (trunkSyncRound m))
    refine ⟨?_, ?_, ?_⟩
    · intro a ha
      rw [List.mem_append] at ha
      rcases ha with h1 | h2
      · exact trunkSyncRound_normal m a h1
      · exact hrec.1 a h2
    · intro m' hne
      rw [hrec.2.1 m' hne, trunkSyncRound_preserves_other_machine hne]
    · intro hm m' hm'
      exact hrec.2.2 (trunkSyncRound_preserves_ready hm hm) m' (trunkSyncRound_preserves_ready hm hm')

private theorem noForcePush_of_normal {a : Act} (h : a.isNormal = true) :
    a.noForcePush = true := by
  cases a <;> simp_all [Act.isNormal, Act.noForcePush]

/-- Phase 1: sequentially converge each machine in `ms` so either some machine hits `mainConflict`,
or every `m ∈ ms` has its `main` already an ancestor of `remote.shared`. -/
private theorem converge_phase1 :
    ∀ (ms : List MachineId) (s : State),
      TrunkInv s → (∀ m ∈ ms, machineReady s m) →
      ∃ acts : List Act,
        (∀ a ∈ acts, a.isNormal = true) ∧
        let s' := run {} s acts
        TrunkInv s' ∧
        (∀ m', machineReady s m' → machineReady s' m') ∧
        (∀ m', m' ∉ ms → (s'.machines m').main = (s.machines m').main) ∧
        ((∃ m ∈ ms, (s'.machines m).sync.mainConflict = true) ∨
          (ms = [] ∨ ∃ sh, s'.remote.shared = some sh ∧
            ∀ m ∈ ms, isAncestor s'.dag (s'.machines m).main sh = true)) := by
  intro ms
  induction ms with
  | nil =>
    intro s ht _
    exact ⟨[], (fun _ h => by cases h), ht, (fun _ h => h), (fun _ _ => rfl), Or.inr (Or.inl rfl)⟩
  | cons m0 rest ih =>
    intro s ht hready
    have hm0 : machineReady s m0 := hready m0 (List.Mem.head _)
    have ⟨n, ht1, hres1⟩ := converge_one_machine ht hm0
    let acts1 := (List.replicate n (trunkSyncRound m0)).flatten
    have hprops1 := replicate_rounds_props (s := s) (m := m0) n
    rcases hres1 with ⟨sh1, hsh1, hmain1⟩ | hmc1
    · have ⟨acts2, hnorm2, ht2, hready2, hother2, hres2⟩ := ih (run {} s acts1) ht1
        (fun m hm => hprops1.2.2 hm0 m (hready m (List.Mem.tail _ hm)))
      refine ⟨acts1 ++ acts2, ?_, ?_⟩
      · intro a ha; rw [List.mem_append] at ha
        rcases ha with h1 | h2
        · exact hprops1.1 a h1
        · exact hnorm2 a h2
      · rw [run_append]
        refine ⟨ht2, fun m' hm' => hready2 m' (hprops1.2.2 hm0 m' hm'), ?_, ?_⟩
        · intro m' hnotin
          have hne0 : m' ≠ m0 := fun h => hnotin (h ▸ List.Mem.head _)
          have hnotr : m' ∉ rest := fun h => hnotin (List.Mem.tail _ h)
          rw [hother2 m' hnotr, hprops1.2.1 m' hne0]
        · rcases hres2 with ⟨mc, hmcMem, hmcTrue⟩ | hnilOrSh
          · exact Or.inl ⟨mc, List.Mem.tail _ hmcMem, hmcTrue⟩
          · rcases hnilOrSh with rfl | ⟨sh2, hsh2, hancRest⟩
            · have ⟨sh2, hsh2, hsh12⟩ := run_shared_append_only ht1.toFullBasicInv acts2
                (fun a ha => noForcePush_of_normal (hnorm2 a ha)) hsh1
              refine Or.inr (Or.inr ⟨sh2, hsh2, fun m hm => ?_⟩)
              simp only [List.mem_singleton] at hm; subst hm
              rw [hother2 m (by simp), hmain1]
              exact hsh12
            · have ⟨sh2', hsh2', hsh12⟩ := run_shared_append_only ht1.toFullBasicInv acts2
                (fun a ha => noForcePush_of_normal (hnorm2 a ha)) hsh1
              rw [hsh2] at hsh2'; injection hsh2' with heq; subst heq
              refine Or.inr (Or.inr ⟨sh2, hsh2, fun m hm => ?_⟩)
              simp only [List.mem_cons] at hm
              rcases hm with rfl | hmRest
              · by_cases hmIn : m ∈ rest
                · exact hancRest m hmIn
                · rw [hother2 m hmIn, hmain1]; exact hsh12
              · exact hancRest m hmRest
    · refine ⟨acts1, hprops1.1, ht1, fun m' hm' => hprops1.2.2 hm0 m' hm', ?_,
        Or.inl ⟨m0, List.Mem.head _, hmc1⟩⟩
      intro m' hnotin
      have hne0 : m' ≠ m0 := fun h => hnotin (h ▸ List.Mem.head _)
      rw [hprops1.2.1 m' hne0]

/-- Phase 2: once every machine in `todo` has its `main` as an ancestor of `remote.shared = some sh`,
one `trunkSyncRound` per machine fast-forwards all of them to `sh` without moving `remote.shared`. -/
private theorem converge_phase2 :
    ∀ (todo : List MachineId) (s : State) (sh : CommitId),
      TrunkInv s → s.remote.shared = some sh →
      (∀ m ∈ todo, machineReady s m) →
      (∀ m ∈ todo, isAncestor s.dag (s.machines m).main sh = true) →
      let acts := todo.flatMap trunkSyncRound
      (∀ a ∈ acts, a.isNormal = true) ∧
      let s' := run {} s acts
      TrunkInv s' ∧
      s'.remote.shared = some sh ∧
      (∀ m ∈ todo, (s'.machines m).main = sh) ∧
      (∀ m, m ∉ todo → (s'.machines m).main = (s.machines m).main) := by
  intro todo
  induction todo with
  | nil =>
    intro s sh ht hrem _ _
    exact ⟨(fun _ h => by cases h), ht, hrem, (fun _ h => by cases h), (fun _ _ => rfl)⟩
  | cons m0 rest ih =>
    intro s sh ht hrem hready hanc
    have hm0 : machineReady s m0 := hready m0 (List.Mem.head _)
    have hanc0 : isAncestor s.dag (s.machines m0).main sh = true := hanc m0 (List.Mem.head _)
    have hff0 := trunkSyncRound_fast_forward ht hrem hm0 hanc0
    have ht1 := trunkSyncRound_trunkInv ht m0
    have hp1 : DagPrefix s.dag (run {} s (trunkSyncRound m0)).dag :=
      run_dagPrefix {} s (trunkSyncRound m0)
    have hshLt := ht.sharedLt sh hrem
    have hancRest1 : ∀ m ∈ rest,
        isAncestor (run {} s (trunkSyncRound m0)).dag
          ((run {} s (trunkSyncRound m0)).machines m).main sh = true := by
      intro m hm
      by_cases heq : m = m0
      · subst heq; rw [hff0.2]; exact isAncestor_refl _ sh
      · rw [trunkSyncRound_preserves_other_machine heq, isAncestor_prefix ht.dagWf hp1 hshLt]
        exact hanc m (List.Mem.tail _ hm)
    have hrec := ih (run {} s (trunkSyncRound m0)) sh ht1 hff0.1
      (fun m hm => trunkSyncRound_preserves_ready hm0 (hready m (List.Mem.tail _ hm)))
      hancRest1
    have hflat : (m0 :: rest).flatMap trunkSyncRound =
        trunkSyncRound m0 ++ rest.flatMap trunkSyncRound := rfl
    rw [hflat]
    refine ⟨?_, ?_⟩
    · intro a ha; rw [List.mem_append] at ha
      rcases ha with h1 | h2
      · exact trunkSyncRound_normal m0 a h1
      · exact hrec.1 a h2
    · rw [run_append]
      refine ⟨hrec.2.1, hrec.2.2.1, ?_, ?_⟩
      · intro m hm; simp only [List.mem_cons] at hm
        rcases hm with rfl | hmRest
        · by_cases hmIn : m ∈ rest
          · exact hrec.2.2.2.1 m hmIn
          · rw [hrec.2.2.2.2 m hmIn, hff0.2]
        · exact hrec.2.2.2.1 m hmRest
      · intro m hnotin
        have hne0 : m ≠ m0 := fun h => hnotin (h ▸ List.Mem.head _)
        have hnotr : m ∉ rest := fun h => hnotin (List.Mem.tail _ h)
        rw [hrec.2.2.2.2 m hnotr, trunkSyncRound_preserves_other_machine hne0]

/-- **Property 2 (`靠拢`)**: From any `TrunkInv s` and any finite list `ms` of online,
non-forgotten machines, there exists a finite sequence of normal sync actions `acts` bringing
every machine `m ∈ ms` to the exact same `remote.shared` commit (and hence identical tree
content `treeOf`), unless some `m ∈ ms` hits `mainConflict = true` (blocked by a conflicting
plain git commit on its local `main`). -/
theorem converge_all_machines {s : State} (ht : TrunkInv s) (ms : List MachineId)
    (hready : ∀ m ∈ ms, machineReady s m) :
    ∃ acts : List Act,
      (∀ a ∈ acts, a.isNormal = true) ∧
      let s' := run {} s acts
      TrunkInv s' ∧
      ((∃ m ∈ ms, (s'.machines m).sync.mainConflict = true) ∨
        (ms = [] ∨
          ∃ shFin, s'.remote.shared = some shFin ∧
            ∀ m ∈ ms, (s'.machines m).main = shFin ∧
              treeOf s'.dag (s'.machines m).main = treeOf s'.dag shFin)) := by
  have ⟨acts1, hnorm1, ht1, hready1, _, hres1⟩ := converge_phase1 ms s ht hready
  rcases hres1 with hmc | hnilOrSh
  · exact ⟨acts1, hnorm1, ht1, Or.inl hmc⟩
  · rcases hnilOrSh with rfl | ⟨sh1, hsh1, hanc1⟩
    · exact ⟨acts1, hnorm1, ht1, Or.inr (Or.inl rfl)⟩
    · have hp2 := converge_phase2 ms (run {} s acts1) sh1 ht1 hsh1
        (fun m hm => hready1 m (hready m hm)) hanc1
      refine ⟨acts1 ++ ms.flatMap trunkSyncRound, ?_, ?_⟩
      · intro a ha; rw [List.mem_append] at ha
        rcases ha with h1 | h2
        · exact hnorm1 a h1
        · exact hp2.1 a h2
      · rw [run_append]
        refine ⟨hp2.2.1, Or.inr (Or.inr ⟨sh1, hp2.2.2.1, fun m hm => ?_⟩)⟩
        have hmain := hp2.2.2.2.1 m hm
        exact ⟨hmain, by rw [hmain]⟩

end Multi
