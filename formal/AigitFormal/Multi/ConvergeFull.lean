import AigitFormal.Multi.ConvergeFullStep

/-!
# Multi-machine protocol: Full-Round Convergence (F-18) & Multi-Round Race Progress (F-26)

Proves:
* `MultiRoundRun` & `multi_round_race_progress` (Property 8, F-26): across any `k` consecutive
  rounds with arbitrary environment activity exposing a clean machine ahead/diverged from
  `remote.shared` (even if it loses races and rolls back), `remote.shared` strictly advances
  at least `k` times (`sh + k ≤ shFin`).
* `trunkMicroAct_preserves_landedReconciled`: every `TrunkMicroAct` preserves `LandedReconciled`.
* `converge_reenqueue_sweep`: from any converged shared trunk `sh`, one finite sweep of
  `syncPull` + `syncReenqueueReverted` + `trunkSyncRound` settles every machine's re-enqueue
  queue via `LandOnlyExt` without ever introducing a conflict or rollback.
* `converge_all_full_rounds` (Property 2, F-18): starting from any clean `FairClean` and
  `LandedReconciled` state, for EVERY fair interleaving scheduler `sched` (with arbitrary
  `killSync` and `lostAnswer = true`), trunk sync converges to a common `sh1`, and one finite
  re-enqueue + fast-forward sweep brings every `m ∈ ms` to the same shared commit `shFin` AND
  a complete re-enqueue fixed point (`doSyncReenqueueReverted {} (step {} sFin (.syncPull m)) m = step {} sFin (.syncPull m)`).
-/

namespace Multi

/-! ## Property 8 (F-26): Multi-round progress across consecutive rounds with losers -/

/-- Multi-round execution trace alternating an environment step `env i` (new local landings,
concurrent pushes, etc.) with finite normal `trunkSyncRound`s. -/
inductive MultiRoundRun (env : Nat → State → State) : Nat → State → State → Prop where
  | zero (s : State) : MultiRoundRun env 0 s s
  | succ {k : Nat} {s sMid sFin : State} (m : MachineId) (n : Nat) :
      sMid = run {} (env k s) (List.replicate n (trunkSyncRound m)).flatten →
      MultiRoundRun env k sMid sFin →
      MultiRoundRun env (k + 1) s sFin

/-- **Property 8 (F-26, multi-round progress)**: across any `k` consecutive rounds where before
each round an environment step leaves at least one ready, clean machine ahead of or diverged from
`remote.shared` (even if it loses races and must roll back), `remote.shared` strictly advances at
least `k` times (`sh + k ≤ shFin` with `isAncestor sFin.dag sh shFin = true`). -/
theorem multi_round_race_progress (env : Nat → State → State)
    (henv : ∀ i s sh, TrunkInv s → s.remote.shared = some sh →
      let sE := env i s
      TrunkInv sE ∧ DagPrefix s.dag sE.dag ∧
      ∃ shE m, sE.remote.shared = some shE ∧ isAncestor sE.dag sh shE = true ∧
        machineReady sE m ∧
        isAncestor sE.dag (sE.machines m).main shE = false ∧
        hasHumanCommitInSegment sE.dag (mergeBase sE.dag shE (sE.machines m).main) (sE.machines m).main = false ∧
        (sE.machines m).preLandBlocksRollback = false) :
    ∀ (k : Nat) (s : State) (sh : CommitId),
      TrunkInv s → s.remote.shared = some sh →
      ∃ (sFin : State) (shFin : CommitId),
        MultiRoundRun env k s sFin ∧ DagPrefix s.dag sFin.dag ∧
        TrunkInv sFin ∧ sFin.remote.shared = some shFin ∧
        isAncestor sFin.dag sh shFin = true ∧ sh + k ≤ shFin := by
  intro k; induction k with
  | zero =>
    intro s sh ht hrem
    exact ⟨s, sh, .zero s, DagPrefix.refl _, ht, hrem, isAncestor_refl _ sh, Nat.le_refl _⟩
  | succ k ih =>
    intro s sh ht hrem
    have ⟨htE, hpE, shE, m, hshE, hshAncE, hmE, hnotAncE, hnoHumE, hnoBlE⟩ := henv k s sh ht hrem
    have ⟨n, _, htMid, shMid, hshMid, hneMid, hancMid⟩ :=
      race_round_progress_with_losers htE hshE hmE hnotAncE hnoHumE hnoBlE
    let sMid := run {} (env k s) (List.replicate n (trunkSyncRound m)).flatten
    have hpMid : DagPrefix (env k s).dag sMid.dag := run_dagPrefix {} _ _
    have hshMidAnc : isAncestor sMid.dag sh shMid = true :=
      isAncestor_trans htMid.dagWf
        (by rwa [isAncestor_prefix htE.dagWf hpMid (htE.sharedLt shE hshE)]) hancMid
    have hltE : sh ≤ shE := isAncestor_le htE.dagWf hshAncE
    have hltMid : shE < shMid := Nat.lt_of_le_of_ne (isAncestor_le htMid.dagWf hancMid) hneMid.symm
    have ⟨sFin, shFin, hrunFin, hpFin, htFin, hshFin, hancFin, haddFin⟩ := ih sMid shMid htMid hshMid
    have hancTotal : isAncestor sFin.dag sh shFin = true :=
      isAncestor_trans htFin.dagWf
        (by rwa [isAncestor_prefix htMid.dagWf hpFin (htMid.sharedLt shMid hshMid)]) hancFin
    have hbound : sh + (k + 1) ≤ shFin := by
      have h1 : sh + 1 ≤ shMid := Nat.succ_le_of_lt (Nat.lt_of_le_of_lt hltE hltMid)
      have h2 : (sh + 1) + k ≤ shMid + k := Nat.add_le_add_right h1 k
      have h3 : sh + (k + 1) = (sh + 1) + k := by
        rw [Nat.add_assoc, Nat.add_comm 1 k, ← Nat.add_assoc]
      rw [h3]; exact Nat.le_trans h2 haddFin
    exact ⟨sFin, shFin, .succ m n rfl hrunFin,
      DagPrefix.trans (DagPrefix.trans hpE hpMid) hpFin,
      htFin, hshFin, hancTotal, hbound⟩

/-! ## Preservation of `LandedReconciled` & `doSyncPull` helper -/

theorem changeHasAnyTrunkLiveLanding_prefix {d1 d2 : Dag} (hwf1 : DagWf d1)
    (hrt1 : RevertTargetsLt d1) (hp : DagPrefix d1 d2)
    {tip : CommitId} (htip : tip < d1.length) (ch : ChangeId) :
    changeHasAnyTrunkLiveLanding false d2 tip ch = changeHasAnyTrunkLiveLanding false d1 tip ch := by
  apply Bool.eq_iff_iff.mpr
  unfold changeHasAnyTrunkLiveLanding
  simp only [List.any_eq_true, reachSet_prefix hwf1 hp htip]
  constructor
  · rintro ⟨c, hc, hcond⟩
    have hcLt := Nat.lt_of_le_of_lt (isAncestor_le hwf1 ((mem_reachSet hwf1).mp hc)) htip
    rw [commitLanding_prefix hp hcLt] at hcond
    refine ⟨c, hc, ?_⟩
    cases hcl : commitLanding d1 c with
    | none => rw [hcl] at hcond; cases hcond
    | some p =>
      rcases p with ⟨ch', v⟩; rw [hcl] at hcond; dsimp only at hcond ⊢
      rw [liveVersion_prefix hwf1 hrt1 hp false ch v htip] at hcond; exact hcond
  · rintro ⟨c, hc, hcond⟩
    have hcLt := Nat.lt_of_le_of_lt (isAncestor_le hwf1 ((mem_reachSet hwf1).mp hc)) htip
    refine ⟨c, hc, ?_⟩
    rw [commitLanding_prefix hp hcLt]
    cases hcl : commitLanding d1 c with
    | none => rw [hcl] at hcond; cases hcond
    | some p =>
      rcases p with ⟨ch', v⟩; rw [hcl] at hcond; dsimp only at hcond ⊢
      rw [liveVersion_prefix hwf1 hrt1 hp false ch v htip]; exact hcond

theorem landReconciled_of_unchanged {s s' : State} (ht : TrunkInv s) {m : MachineId}
    (hp : DagPrefix s.dag s'.dag) (hm : (s'.machines m).main = (s.machines m).main)
    (hch : (s'.machines m).changes = (s.machines m).changes) (hrec : LandedReconciled s m) :
    LandedReconciled s' m := by
  intro e he hcl
  rw [hch] at he; rw [hm, changeHasAnyTrunkLiveLanding_prefix ht.dagWf ht.revertTargets hp (ht.mainLt m)]
  exact hrec e he hcl

theorem inspectSelfSheet_main_changes {s : State} {m : MachineId} :
    (inspectSelfSheet {} s m (s.machines m)).1.main = (s.machines m).main ∧
    (inspectSelfSheet {} s m (s.machines m)).1.changes = (s.machines m).changes := by
  unfold inspectSelfSheet
  cases findRemoteSheet s.remote.sheets m with
  | none => exact ⟨rfl, rfl⟩
  | some rs =>
    cases rs with
    | forgotten _ => exact ⟨rfl, rfl⟩
    | active sh => dsimp only; split <;> exact ⟨rfl, rfl⟩

theorem doSyncPull_ready_props {s : State} {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh) (hm : machineReady s m) :
    let s1 := doSyncPull {} s m
    s1.dag = s.dag ∧ s1.remote = s.remote ∧
    (s1.machines m).main = (s.machines m).main ∧
    (s1.machines m).changes = (s.machines m).changes ∧
    (s1.machines m).knownVersions = (s.machines m).knownVersions ∧
    (s1.machines m).reqLog = (s.machines m).reqLog ∧
    (s1.machines m).sync.lastShared = some sh ∧
    (∀ m', m' ≠ m → s1.machines m' = s.machines m') ∧
    (∀ m', machineReady s m' → machineReady s1 m') := by
  rcases hm with ⟨hon, hnf, hnd, hself⟩
  rcases inspectSelfSheet_of_ready hself with ⟨hinOk, hinMain, hinCh, hinKv, hinOn, hinFg, hinDup, hinSite, _⟩
  have hinReq := inspectSelfSheet_reqLog_eq hself
  dsimp only; unfold doSyncPull
  simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
    hinOk, updMachine_same, hinMain, hinCh, hinKv, hinReq, hrem]
  refine ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial,
    fun m' hne => by simp only [updMachine_other hne],
    fun m' hm' => by
      by_cases heq : m' = m
      · subst heq
        simp only [machineReady, selfSheetOk, updMachine_same, hinOn, hinFg, hinDup, hinSite]
        exact ⟨hon, hnf, hnd, hself⟩
      · simp only [machineReady, selfSheetOk, updMachine_other heq]; exact hm'⟩

theorem trunkMicroAct_preserves_landedReconciled {s : State} (ht : TrunkInv s) {ms : List MachineId}
    {a : Act} (ha : TrunkMicroAct ms a) {m' : MachineId} (hrec : LandedReconciled s m') :
    LandedReconciled (step {} s a) m' := by
  have hp := step_dagPrefix {} s a
  rcases ha with ⟨m, hm, rfl | rfl | rfl | ⟨lost, rfl⟩ | rfl | rfl⟩
  · -- syncAsk
    have hmc : ((step {} s (.syncAsk m)).machines m').main = (s.machines m').main ∧
        ((step {} s (.syncAsk m)).machines m').changes = (s.machines m').changes := by
      change ((doSyncAsk {} s m).machines m').main = _ ∧ ((doSyncAsk {} s m).machines m').changes = _
      unfold doSyncAsk; dsimp only
      by_cases hguard : (!(s.machines m).online || (s.machines m).forgotten || (s.machines m).dupMachine) = true
      · simp only [hguard, ↓reduceIte]; exact ⟨trivial, trivial⟩
      · simp only [Bool.eq_false_iff.mpr hguard, Bool.false_eq_true, ↓reduceIte]
        by_cases h : m' = m
        · subst h; simp only [updMachine_same, inspectSelfSheet_main_changes.1, inspectSelfSheet_main_changes.2]; exact ⟨trivial, trivial⟩
        · simp only [updMachine_other h]; exact ⟨trivial, trivial⟩
    exact landReconciled_of_unchanged ht hp hmc.1 hmc.2 hrec
  · -- syncPull
    have hmc : ((step {} s (.syncPull m)).machines m').main = (s.machines m').main ∧
        ((step {} s (.syncPull m)).machines m').changes = (s.machines m').changes := by
      change ((doSyncPull {} s m).machines m').main = _ ∧ ((doSyncPull {} s m).machines m').changes = _
      unfold doSyncPull; dsimp only
      by_cases hguard : (!(s.machines m).online || (s.machines m).forgotten || (s.machines m).dupMachine) = true
      · simp only [hguard, ↓reduceIte]; exact ⟨trivial, trivial⟩
      · simp only [Bool.eq_false_iff.mpr hguard, Bool.false_eq_true, ↓reduceIte]
        by_cases hok : (inspectSelfSheet {} s m (s.machines m)).2 = true
        · simp only [hok, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
          by_cases h : m' = m
          · subst h; simp only [updMachine_same, inspectSelfSheet_main_changes.1, inspectSelfSheet_main_changes.2]; exact ⟨trivial, trivial⟩
          · simp only [updMachine_other h]; exact ⟨trivial, trivial⟩
        · simp only [Bool.eq_false_iff.mpr hok, Bool.not_false, ↓reduceIte]
          by_cases h : m' = m
          · subst h; simp only [updMachine_same, inspectSelfSheet_main_changes.1, inspectSelfSheet_main_changes.2]; exact ⟨trivial, trivial⟩
          · simp only [updMachine_other h]; exact ⟨trivial, trivial⟩
    exact landReconciled_of_unchanged ht hp hmc.1 hmc.2 hrec
  · -- syncComputeMerge
    by_cases h : m' = m
    · subst h
      change LandedReconciled (doSyncComputeMerge {} s m') m'
      unfold doSyncComputeMerge; dsimp only
      split; · exact hrec
      cases (s.machines m').sync.lastShared with
      | none =>
        exact landReconciled_of_unchanged ht (DagPrefix.refl _) (by simp [updMachine_same]) (by simp [updMachine_same]) hrec
      | some sh =>
        dsimp only
        split
        · exact landReconciled_of_unchanged ht (DagPrefix.refl _) (by simp [updMachine_same]) (by simp [updMachine_same]) hrec
        · split
          · exact landReconciled_of_unchanged ht (DagPrefix.refl _) (by simp [updMachine_same]) (by simp [updMachine_same]) hrec
          · split
            · exact landReconciled_of_unchanged ht (DagPrefix.refl _) (by simp [updMachine_same]) (by simp [updMachine_same]) hrec
            · cases merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m').main))
                (treeOf s.dag sh) (treeOf s.dag (s.machines m').main) with
              | ok mergedTree =>
                exact landReconciled_of_unchanged ht (internCommit_prefix _ _)
                  (by simp [updMachine_same]) (by simp [updMachine_same]) hrec
              | conflict files =>
                dsimp only; unfold rollbackLostRace
                simp only [Bool.false_eq_true, ↓reduceIte]
                split
                · exact landReconciled_of_unchanged ht (DagPrefix.refl _) (by simp [updMachine_same]) (by simp [updMachine_same]) hrec
                · split
                  · exact landReconciled_of_unchanged ht (DagPrefix.refl _) (by simp [updMachine_same]) (by simp [updMachine_same]) hrec
                  · cases hkr : kernelRollback {} s m' _ _ with
                    | preLandBlocked =>
                      exact landReconciled_of_unchanged ht (DagPrefix.refl _) (by simp [updMachine_same]) (by simp [updMachine_same]) hrec
                    | noop =>
                      exact landReconciled_of_unchanged ht (DagPrefix.refl _) (by simp [updMachine_same]) (by simp [updMachine_same]) hrec
                    | ok s1 =>
                      unfold kernelRollback at hkr; dsimp only at hkr
                      split at hkr; · cases hkr
                      split at hkr; · cases hkr
                      split at hkr; · cases hkr
                      injection hkr with hs1; subst hs1
                      intro e he hcl; simp only [updMachine_same] at he ⊢
                      exact reconcileChangesOnMain_landedReconciled _ { s.machines m' with main := _ } e he hcl
    · have hoth := trunkMicroAct_notOn_other (s := s) (ms := ms) ⟨m, hm, Or.inr (Or.inr (Or.inl rfl))⟩ (by simpa [Act.notOn] using Ne.symm h)
      exact landReconciled_of_unchanged ht hp (by rw [hoth]) (by rw [hoth]) hrec
  · -- syncPush
    have hmc : ((step {} s (.syncPush m lost)).machines m').main = (s.machines m').main ∧
        ((step {} s (.syncPush m lost)).machines m').changes = (s.machines m').changes := by
      change ((doSyncPush {} s m lost).machines m').main = _ ∧ ((doSyncPush {} s m lost).machines m').changes = _
      unfold doSyncPush; dsimp only
      by_cases hguard : (!(s.machines m).online || (s.machines m).forgotten || (s.machines m).dupMachine) = true
      · simp only [hguard, ↓reduceIte]; exact ⟨trivial, trivial⟩
      · simp only [Bool.eq_false_iff.mpr hguard, Bool.false_eq_true, ↓reduceIte]
        by_cases hok : (inspectSelfSheet {} s m (s.machines m)).2 = true
        · simp only [hok, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
          split
          · by_cases h : m' = m
            · subst h; simp only [updMachine_same, inspectSelfSheet_main_changes.1, inspectSelfSheet_main_changes.2]; exact ⟨trivial, trivial⟩
            · simp only [updMachine_other h]; exact ⟨trivial, trivial⟩
          · by_cases h : m' = m
            · subst h; simp only [updMachine_same, inspectSelfSheet_main_changes.1, inspectSelfSheet_main_changes.2]; exact ⟨trivial, trivial⟩
            · simp only [updMachine_other h]; exact ⟨trivial, trivial⟩
        · simp only [Bool.eq_false_iff.mpr hok, Bool.not_false, ↓reduceIte]
          by_cases h : m' = m
          · subst h; simp only [updMachine_same, inspectSelfSheet_main_changes.1, inspectSelfSheet_main_changes.2]; exact ⟨trivial, trivial⟩
          · simp only [updMachine_other h]; exact ⟨trivial, trivial⟩
    exact landReconciled_of_unchanged ht hp hmc.1 hmc.2 hrec
  · -- syncAdvanceLocal
    by_cases h : m' = m
    · subst h; change LandedReconciled (doSyncAdvanceLocal {} s m') m'
      unfold doSyncAdvanceLocal; dsimp only
      split; · exact hrec
      cases (s.machines m').sync.lastShared with
      | none => exact hrec
      | some sh =>
        simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
        unfold kernelAdvanceShared; dsimp only
        split; · exact hrec
        intro e he hcl; simp only [updMachine_same] at he ⊢
        exact reconcileChangesOnMain_landedReconciled s.dag { s.machines m' with main := sh } e he hcl
    · have hoth := trunkMicroAct_notOn_other (s := s) (ms := ms) ⟨m, hm, Or.inr (Or.inr (Or.inr (Or.inr (Or.inl rfl))))⟩ (by simpa [Act.notOn] using Ne.symm h)
      exact landReconciled_of_unchanged ht hp (by rw [hoth]) (by rw [hoth]) hrec
  · -- killSync
    apply landReconciled_of_unchanged ht hp _ _ hrec
    · by_cases h : m' = m; · subst h; change ((doKillSync s m').machines m').main = _; simp [doKillSync, updMachine_same]
      · change ((doKillSync s m).machines m').main = _; simp [doKillSync, updMachine_other h]
    · by_cases h : m' = m; · subst h; change ((doKillSync s m').machines m').changes = _; simp [doKillSync, updMachine_same]
      · change ((doKillSync s m).machines m').changes = _; simp [doKillSync, updMachine_other h]

theorem run_trunkMicroAct_preserves_landedReconciled {ms : List MachineId} {acts : List Act}
    (hacts : ∀ a ∈ acts, TrunkMicroAct ms a) :
    ∀ s, TrunkInv s → (∀ m ∈ ms, LandedReconciled s m) →
      TrunkInv (run {} s acts) ∧ (∀ m ∈ ms, LandedReconciled (run {} s acts) m) := by
  induction acts with
  | nil => intro s ht hrec; exact ⟨ht, hrec⟩
  | cons a rest ih =>
    intro s ht hrec
    have ha := hacts a (List.Mem.head _)
    exact ih (fun x hx => hacts x (List.Mem.tail _ hx)) (step {} s a)
      (step_trunkInv ht (trunkMicroAct_isNormal ha))
      (fun m hm => trunkMicroAct_preserves_landedReconciled ht ha (hrec m hm))

theorem fairStep_all_micro {ms : List MachineId} {s : State} {sh : CommitId} {acts : List Act}
    (hf : FairStep ms s sh acts) : ∀ a ∈ acts, TrunkMicroAct ms a := by
  cases hf with
  | pushAttempt pre mid1 mid2 post m hm _ hpre hmid1 hmid2 hpost =>
    intro a ha; simp only [List.mem_append, List.mem_singleton] at ha
    rcases ha with (((((h1 | rfl) | h2) | rfl) | h3) | rfl) | h4
    · exact hpre a h1
    · exact ⟨m, hm, Or.inr (Or.inl rfl)⟩
    · exact (hmid1 a h2).1
    · exact ⟨m, hm, Or.inr (Or.inr (Or.inl rfl))⟩
    · exact (hmid2 a h3).1
    · exact ⟨m, hm, Or.inr (Or.inr (Or.inr (Or.inl ⟨false, rfl⟩)))⟩
    · exact hpost a h4
  | advanceAttempt pre mid1 post m hm _ _ hpre hmid1 hpost =>
    intro a ha; simp only [List.mem_append, List.mem_singleton] at ha
    rcases ha with (((h1 | rfl) | h2) | rfl) | h3
    · exact hpre a h1
    · exact ⟨m, hm, Or.inr (Or.inl rfl)⟩
    · exact (hmid1 a h2).1
    · exact ⟨m, hm, Or.inr (Or.inr (Or.inr (Or.inr (Or.inl rfl))))⟩
    · exact hpost a h3

/-! ## Property 2 (F-18): Re-enqueue sweep & full-round convergence -/

/-- One finite sweep of `syncPull` + `syncReenqueueReverted` + `trunkSyncRound` over `todo ⊆ allMs`
from a converged shared trunk `sh` lands every re-enqueueable reverted version via `LandOnlyExt`
and fast-forwards all machines without ever colliding or reverting. -/
theorem converge_reenqueue_sweep (allMs : List MachineId) :
    ∀ (todo settled : List MachineId) (s : State) (sh : CommitId),
      (∀ m ∈ settled, m ∈ allMs) → (∀ m ∈ todo, m ∈ allMs) →
      TrunkInv s → s.remote.shared = some sh →
      (∀ m ∈ allMs, machineReady s m ∧ (s.machines m).main = sh ∧ LandedReconciled s m) →
      (∀ m ∈ settled, ReenqueueSettledAt s m sh) →
      ∃ (acts : List Act) (shFin : CommitId),
        (∀ a ∈ acts, a.isNormal = true) ∧
        let sFin := run {} s acts
        TrunkInv sFin ∧ sFin.remote.shared = some shFin ∧
        LandOnlyExt s.dag sFin.dag sh shFin ∧
        (∀ m ∈ allMs, machineReady sFin m ∧ (sFin.machines m).main = shFin ∧ LandedReconciled sFin m) ∧
        (∀ m ∈ settled ++ todo, ReenqueueSettledAt sFin m shFin) := by
  intro todo; induction todo with
  | nil =>
    intro settled s sh _ _ ht hrem hall hsettled
    exact ⟨[], sh, (fun _ h => by cases h), ht, hrem, landOnlyExt_refl _ _, hall, by simpa [run] using hsettled⟩
  | cons m0 rest ih =>
    intro settled s sh hsettledIn htodoIn ht hrem hall hsettled
    have hm0In : m0 ∈ allMs := htodoIn m0 (List.Mem.head _)
    have ⟨hm0R, hm0Main, hm0Rec⟩ := hall m0 hm0In
    let s1 := doSyncPull {} s m0
    have ht1 : TrunkInv s1 := step_trunkInv ht (a := .syncPull m0) rfl
    have ⟨h1d, h1r, h1m0', h1ch0, h1kv0, h1req0, h1ls0, h1oth, h1ready⟩ := doSyncPull_ready_props hrem hm0R
    have h1m0 : (s1.machines m0).main = sh := h1m0'.trans hm0Main
    have h1rec : ∀ m ∈ allMs, LandedReconciled s1 m := fun m hm => by
      by_cases heq : m = m0
      · subst heq; exact landReconciled_of_unchanged ht (by rw [h1d]; exact DagPrefix.refl _) h1m0' h1ch0 hm0Rec
      · exact landReconciled_of_unchanged ht (by rw [h1d]; exact DagPrefix.refl _) (by rw [h1oth m heq]) (by rw [h1oth m heq]) (hall m hm).2.2
    have h1settled : ∀ m ∈ settled, ReenqueueSettledAt s1 m sh := fun m hm => by
      have hset := hsettled m hm; intro r tL v eC hmem; rw [h1d] at hmem
      by_cases heq : m = m0
      · subst heq
        rcases hset r tL v eC hmem with h1 | h2 | h3 | h4
        · exact Or.inl (by rw [h1d]; exact h1)
        · exact Or.inr (Or.inl (by rw [h1d, h1req0]; exact h2))
        · exact Or.inr (Or.inr (Or.inl (by rw [h1kv0]; exact h3)))
        · exact Or.inr (Or.inr (Or.inr (by rw [h1d, h1ch0, h1kv0]; exact h4)))
      · rcases hset r tL v eC hmem with h1 | h2 | h3 | h4
        · exact Or.inl (by rw [h1d]; exact h1)
        · exact Or.inr (Or.inl (by rw [h1d, h1oth m heq]; exact h2))
        · exact Or.inr (Or.inr (Or.inl (by rw [h1oth m heq]; exact h3)))
        · exact Or.inr (Or.inr (Or.inr (by rw [h1d, h1oth m heq]; exact h4)))
    let s2 := doSyncReenqueueReverted {} s1 m0
    have ⟨ht2, hext2, h2rem, h2oth, h2ready, h2recM0, h2setM0⟩ :=
      doSyncReenqueueReverted_settles ht1 (by rw [h1r]; exact hrem) (h1ready m0 hm0R) h1m0 h1ls0 (h1rec m0 hm0In)
    let sh' := (s2.machines m0).main
    let s3 := run {} s2 (trunkSyncRound m0)
    have ht3 : TrunkInv s3 := trunkSyncRound_trunkInv ht2 m0
    have hm2R := h2ready m0 (h1ready m0 hm0R)
    have ⟨h3d, h3r, h3m0, h3ch0, h3kv0, h3req0⟩ :=
      trunkSyncRound_push_ahead (s := s2) (by rw [h2rem, h1r, hrem]) hm2R rfl hext2.2.1
    have h3oth : ∀ m', m' ≠ m0 → s3.machines m' = s2.machines m' := fun _ hne => trunkSyncRound_preserves_other_machine hne
    have h3ready : ∀ m', machineReady s2 m' → machineReady s3 m' := fun _ hm' => trunkSyncRound_preserves_ready hm2R hm'
    have hffAll : ∀ (xs : List MachineId) (st : State),
        (∀ m ∈ xs, m ∈ allMs) →
        TrunkInv st → st.dag = s2.dag → st.remote.shared = some sh' →
        (∀ m ∈ allMs, machineReady st m) →
        (∀ m ∈ xs, (st.machines m).main = sh ∨ (st.machines m).main = sh') →
        (∀ m ∈ xs, LandedReconciled st m) →
        let st' := run {} st (xs.flatMap trunkSyncRound)
        TrunkInv st' ∧ st'.dag = s2.dag ∧ st'.remote.shared = some sh' ∧
        (∀ m ∈ allMs, machineReady st' m) ∧
        (∀ m ∈ xs, (st'.machines m).main = sh' ∧ LandedReconciled st' m ∧
          (st'.machines m).knownVersions = (st.machines m).knownVersions ∧
          (st'.machines m).reqLog = (st.machines m).reqLog ∧
          (∀ ch e, findChange (st.machines m).changes ch = some e →
            ∃ e', findChange (st'.machines m).changes ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true)) ∧
          (∀ ch, findChange (st.machines m).changes ch = none → findChange (st'.machines m).changes ch = none)) ∧
        (∀ m, m ∉ xs → st'.machines m = st.machines m) := by
      intro xs; induction xs with
      | nil =>
        intro st _ hst hd hr hrm _ _
        exact ⟨hst, hd, hr, hrm, (fun _ h => by cases h), (fun _ _ => rfl)⟩
      | cons x xs ihXs =>
        intro st hsub hst hd hr hrm hms hrecs
        have hxR := hrm x (hsub x (List.Mem.head _))
        have hstepX :
            let st1 := run {} st (trunkSyncRound x)
            st1.dag = s2.dag ∧ st1.remote.shared = some sh' ∧ (st1.machines x).main = sh' ∧
            (st1.machines x).knownVersions = (st.machines x).knownVersions ∧
            (st1.machines x).reqLog = (st.machines x).reqLog ∧ LandedReconciled st1 x ∧
            (∀ ch e, findChange (st.machines x).changes ch = some e →
              ∃ e', findChange (st1.machines x).changes ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true)) ∧
            (∀ ch, findChange (st.machines x).changes ch = none → findChange (st1.machines x).changes ch = none) := by
          rcases hms x (List.Mem.head _) with hxm | hxm
          · have hextSelf : LandOnlyExt st.dag st.dag sh sh' := by rw [hd]; exact ⟨DagPrefix.refl _, hext2.2.1, hext2.2.2⟩
            have hf := trunkSyncRound_fast_forward_ext hst hr hxR hxm hextSelf (hrecs x (List.Mem.head _))
            exact ⟨hf.1.trans hd, hf.2.1, hf.2.2.1, hf.2.2.2.1, hf.2.2.2.2.1, hf.2.2.2.2.2.1, hf.2.2.2.2.2.2.1, hf.2.2.2.2.2.2.2⟩
          · have hf := trunkSyncRound_fast_forward_ext hst hr hxR hxm (landOnlyExt_refl _ _) (hrecs x (List.Mem.head _))
            exact ⟨hf.1.trans hd, hf.2.1, hf.2.2.1, hf.2.2.2.1, hf.2.2.2.2.1, hf.2.2.2.2.2.1, hf.2.2.2.2.2.2.1, hf.2.2.2.2.2.2.2⟩
        rcases hstepX with ⟨hxd, hxr, hxm', hxkv, hxreq, hxrec, hxcl, hxno⟩
        let st1 := run {} st (trunkSyncRound x)
        have hst1 := trunkSyncRound_trunkInv hst x
        have hrecCall := ihXs st1 (fun m hm => hsub m (List.Mem.tail _ hm))
          hst1 hxd hxr (fun m hm => trunkSyncRound_preserves_ready hxR (hrm m hm))
          (fun m hm => by
            by_cases heq : m = x
            · subst heq; exact Or.inr hxm'
            · rw [trunkSyncRound_preserves_other_machine heq]; exact hms m (List.Mem.tail _ hm))
          (fun m hm => by
            by_cases heq : m = x
            · subst heq; exact hxrec
            · intro e he hcl; dsimp only [st1] at he ⊢
              rw [trunkSyncRound_preserves_other_machine heq] at he ⊢
              rw [hxd, ← hd]; exact hrecs m (List.Mem.tail _ hm) e he hcl)
        rcases hrecCall with ⟨hfT, hfD, hfR, hfRm, hfXs, hfOth⟩
        have hfl : (x :: xs).flatMap trunkSyncRound = trunkSyncRound x ++ xs.flatMap trunkSyncRound := rfl
        rw [hfl, run_append]
        refine ⟨hfT, hfD, hfR, hfRm, fun m hm => ?_, fun m hnot => ?_⟩
        · simp only [List.mem_cons] at hm
          rcases hm with rfl | hrest
          · by_cases hxin : m ∈ xs
            · have hx2 := hfXs m hxin
              exact ⟨hx2.1, hx2.2.1, hx2.2.2.1.trans hxkv, hx2.2.2.2.1.trans hxreq,
                fun ch e h => by
                  rcases hxcl ch e h with ⟨e1, he1, hc1⟩
                  rcases hx2.2.2.2.2.1 ch e1 he1 with ⟨e2, he2, hc2⟩
                  exact ⟨e2, he2, fun h0 => hc2 (hc1 h0)⟩,
                fun ch h => hx2.2.2.2.2.2 ch (hxno ch h)⟩
            · refine ⟨by rw [hfOth m hxin]; exact hxm', fun e he hcl => by
                  rw [hfOth m hxin] at he; rw [hfD, ← hxd, hfOth m hxin]; exact hxrec e he hcl,
                by rw [hfOth m hxin]; exact hxkv, by rw [hfOth m hxin]; exact hxreq,
                fun ch e h => by rw [hfOth m hxin]; exact hxcl ch e h,
                fun ch h => by rw [hfOth m hxin]; exact hxno ch h⟩
          · by_cases heq : m = x
            · subst heq; have hx2 := hfXs m hrest
              exact ⟨hx2.1, hx2.2.1, hx2.2.2.1.trans hxkv, hx2.2.2.2.1.trans hxreq,
                fun ch e h => by
                  rcases hxcl ch e h with ⟨e1, he1, hc1⟩
                  rcases hx2.2.2.2.2.1 ch e1 he1 with ⟨e2, he2, hc2⟩
                  exact ⟨e2, he2, fun h0 => hc2 (hc1 h0)⟩,
                fun ch h => hx2.2.2.2.2.2 ch (hxno ch h)⟩
            · have hm2 := hfXs m hrest
              rw [trunkSyncRound_preserves_other_machine heq] at hm2
              exact hm2
        · rw [hfOth m (fun h => hnot (List.Mem.tail _ h)),
            trunkSyncRound_preserves_other_machine (fun h => hnot (by subst h; exact List.Mem.head _))]
    have htrNorm : ∀ (m : MachineId) a, a ∈ trunkSyncRound m → a.isNormal = true := by
      intro m a ha; unfold trunkSyncRound at ha
      simp only [List.mem_cons, List.not_mem_nil, or_false] at ha
      rcases ha with rfl | rfl | rfl | rfl <;> rfl
    let stepActs : List Act := [.syncPull m0, .syncReenqueueReverted m0] ++ trunkSyncRound m0 ++ allMs.flatMap trunkSyncRound
    have hstepNorm : ∀ a ∈ stepActs, a.isNormal = true := by
      intro a ha
      simp only [stepActs, List.mem_append, List.mem_cons, List.not_mem_nil, or_false] at ha
      rcases ha with ((rfl | rfl) | htr) | hff
      · rfl
      · rfl
      · exact htrNorm m0 a htr
      · rw [List.mem_flatMap] at hff; rcases hff with ⟨m, _, htr⟩; exact htrNorm m a htr
    have h3mains : ∀ m ∈ allMs, (s3.machines m).main = sh ∨ (s3.machines m).main = sh' := by
      intro m hm; by_cases heq : m = m0
      · subst heq; exact Or.inr h3m0
      · rw [h3oth m heq, h2oth m heq, h1oth m heq]; exact Or.inl (hall m hm).2.1
    have h3recs : ∀ m ∈ allMs, LandedReconciled s3 m := by
      intro m hm; by_cases heq : m = m0
      · subst heq
        exact landReconciled_of_unchanged ht2 (by rw [h3d]; exact DagPrefix.refl _) h3m0 h3ch0 h2recM0
      · exact landReconciled_of_unchanged ht1 (by rw [h3d]; exact hext2.1)
          (by rw [h3oth m heq, h2oth m heq]) (by rw [h3oth m heq, h2oth m heq]) (h1rec m hm)
    let s4 := run {} s3 (allMs.flatMap trunkSyncRound)
    have ⟨ht4, h4d, h4r, h4ready, h4all, _⟩ := hffAll allMs s3 (fun _ h => h) ht3 h3d h3r
      (fun m hm => h3ready m (h2ready m (h1ready m (hall m hm).1))) h3mains h3recs
    have hext04 : LandOnlyExt s.dag s4.dag sh sh' := by rw [h4d, ← h1d]; exact hext2
    have h4settled : ∀ m ∈ settled ++ [m0], ReenqueueSettledAt s4 m sh' := by
      intro m hm; rw [List.mem_append, List.mem_singleton] at hm
      rcases hm with hD | heq
      · have hma := h4all m (hsettledIn m hD)
        by_cases heq : m = m0
        · subst heq
          have hext24 : LandOnlyExt s2.dag s4.dag sh' sh' := by rw [h4d]; exact landOnlyExt_refl _ _
          exact landOnlyExt_preserves_settled ht2 ht4 (ht2.mainLt m) hext24
            (hma.2.2.1.trans h3kv0) (fun r hr => by rw [hma.2.2.2.1, h3req0]; exact hr)
            (fun ch e h => hma.2.2.2.2.1 ch e (by rw [h3ch0]; exact h))
            (fun ch h => hma.2.2.2.2.2 ch (by rw [h3ch0]; exact h)) h2setM0
        · have hext14 : LandOnlyExt s1.dag s4.dag sh sh' := by rw [h4d]; exact hext2
          exact landOnlyExt_preserves_settled ht1 ht4 (by rw [h1d]; exact ht.sharedLt sh hrem) hext14
            (by rw [hma.2.2.1, h3oth m heq, h2oth m heq])
            (fun r hr => by rw [hma.2.2.2.1, h3oth m heq, h2oth m heq]; exact hr)
            (fun ch e h => hma.2.2.2.2.1 ch e (by rw [h3oth m heq, h2oth m heq]; exact h))
            (fun ch h => hma.2.2.2.2.2 ch (by rw [h3oth m heq, h2oth m heq]; exact h)) (h1settled m hD)
      · subst heq
        have hma := h4all m hm0In
        have hext24 : LandOnlyExt s2.dag s4.dag sh' sh' := by rw [h4d]; exact landOnlyExt_refl _ _
        exact landOnlyExt_preserves_settled ht2 ht4 (ht2.mainLt m) hext24
          (hma.2.2.1.trans h3kv0) (fun r hr => by rw [hma.2.2.2.1, h3req0]; exact hr)
          (fun ch e h => hma.2.2.2.2.1 ch e (by rw [h3ch0]; exact h))
          (fun ch h => hma.2.2.2.2.2 ch (by rw [h3ch0]; exact h)) h2setM0
    have ⟨restActs, shFin, hrestNorm, htFin, hremFin, hext4Fin, hallFin, hsettledFin⟩ :=
      ih (settled ++ [m0]) s4 sh'
        (fun m hm => by rw [List.mem_append, List.mem_singleton] at hm; rcases hm with hD | rfl; exact hsettledIn m hD; exact hm0In)
        (fun m hm => htodoIn m (List.Mem.tail _ hm))
        ht4 h4r (fun m hm => ⟨h4ready m hm, (h4all m hm).1, (h4all m hm).2.1⟩) h4settled
    have hrunStep : run {} s stepActs = s4 := by simp only [stepActs, run_append]; rfl
    refine ⟨stepActs ++ restActs, shFin, fun a ha => by
        rw [List.mem_append] at ha; rcases ha with h1 | h2; exact hstepNorm a h1; exact hrestNorm a h2,
      by rw [run_append, hrunStep]; exact htFin,
      by rw [run_append, hrunStep]; exact hremFin,
      by rw [run_append, hrunStep]; exact landOnlyExt_trans ht4.dagWf htFin.dagWf (ht.sharedLt sh hrem) (ht4.sharedLt sh' h4r) hext04 hext4Fin,
      by rw [run_append, hrunStep]; exact hallFin,
      by rw [run_append, hrunStep]; simpa [List.append_assoc] using hsettledFin⟩

/-- **Property 2 (F-18, Full-Round Convergence including `syncReenqueueReverted`)**:
From any clean `FairClean` and `LandedReconciled` state, for EVERY fair interleaving scheduler
`sched` (with arbitrary `killSync` and `lostAnswer = true`):
1. The fair trunk scheduler converges all machines in `ms` to a shared commit `sh1`;
2. One finite normal sweep of re-enqueue + fast-forward rounds then reaches a final state `sFin`
   where `remote.shared = some shFin`, every machine in `ms` has `main = shFin` (hence identical
   trees), AND every machine is at a complete re-enqueue fixed point
   (`doSyncReenqueueReverted {} (step {} sFin (.syncPull m)) m = step {} sFin (.syncPull m)`). -/
theorem converge_all_full_rounds (ms : List MachineId) (sched : State → List Act)
    (hsched : ∀ s sh, FairClean s ms → s.remote.shared = some sh →
      (∃ m ∈ ms, (s.machines m).main ≠ sh) → FairStep ms s sh (sched s))
    {s : State} {sh : CommitId} (hfc : FairClean s ms) (hrem : s.remote.shared = some sh)
    (hrec : ∀ m ∈ ms, LandedReconciled s m) :
    ∃ (n : Nat) (sweepActs : List Act) (shFin : CommitId),
      (∀ a ∈ sweepActs, a.isNormal = true) ∧
      let s1 := iterSched sched n s
      let sFin := run {} s1 sweepActs
      TrunkInv sFin ∧ sFin.remote.shared = some shFin ∧
      isAncestor sFin.dag sh shFin = true ∧
      (∀ m ∈ ms, (sFin.machines m).main = shFin ∧
        treeOf sFin.dag (sFin.machines m).main = treeOf sFin.dag shFin ∧
        doSyncReenqueueReverted {} (step {} sFin (.syncPull m)) m = step {} sFin (.syncPull m)) := by
  have hfairRec : ∀ p s0 sh0, fairPhi s0 sh0 ms = p → FairClean s0 ms → s0.remote.shared = some sh0 →
      (∀ m ∈ ms, LandedReconciled s0 m) →
      ∃ (n : Nat) (sh1 : CommitId),
        let s1 := iterSched sched n s0
        FairClean s1 ms ∧ s1.remote.shared = some sh1 ∧ isAncestor s1.dag sh0 sh1 = true ∧
        (∀ m ∈ ms, (s1.machines m).main = sh1 ∧ LandedReconciled s1 m) := by
    refine lex3_ind (fun p => ∀ s0 sh0, fairPhi s0 sh0 ms = p → FairClean s0 ms → s0.remote.shared = some sh0 →
      (∀ m ∈ ms, LandedReconciled s0 m) → _) ?_
    intro p ih s0 sh0 hp hfc0 hrem0 hrec0
    by_cases hdone : ∀ m ∈ ms, (s0.machines m).main = sh0
    · exact ⟨0, sh0, hfc0, hrem0, isAncestor_refl _ sh0, fun m hm => ⟨hdone m hm, hrec0 m hm⟩⟩
    · have hex : ∃ m ∈ ms, (s0.machines m).main ≠ sh0 :=
        Classical.byContradiction (fun hno => hdone (fun m hm =>
          Classical.byContradiction (fun hne => hno ⟨m, hm, hne⟩)))
      have hstep := hsched s0 sh0 hfc0 hrem0 hex
      have ⟨hfc1, sh1, hrem1, hanc1, hlt1⟩ := fairStep_decreases_phi hfc0 hrem0 hstep
      have ⟨_, hrec1⟩ := run_trunkMicroAct_preserves_landedReconciled (fairStep_all_micro hstep) s0 hfc0.1 hrec0
      rw [hp] at hlt1
      have ⟨n, sh2, hfc2, hrem2, hanc2, hall2⟩ := ih _ hlt1 (run {} s0 (sched s0)) sh1 rfl hfc1 hrem1 hrec1
      have hpIter : ∀ k st, DagPrefix st.dag (iterSched sched k st).dag := by
        intro k; induction k with
        | zero => intro st; exact DagPrefix.refl _
        | succ j ihJ => intro st; exact DagPrefix.trans (run_dagPrefix {} st (sched st)) (ihJ _)
      have hp2 := hpIter n (run {} s0 (sched s0))
      refine ⟨n + 1, sh2, hfc2, hrem2, ?_, hall2⟩
      exact isAncestor_trans hfc2.1.dagWf
        (by rwa [isAncestor_prefix hfc1.1.dagWf hp2 (hfc1.1.sharedLt sh1 hrem1)]) hanc2
  have ⟨n, sh1, hfc1, hrem1, hanc1, hall1⟩ := hfairRec (fairPhi s sh ms) s sh rfl hfc hrem hrec
  let s1 := iterSched sched n s
  have ⟨sweepActs, shFin, hnorm, htFin, hremFin, hextFin, hallFin, hsetFin⟩ :=
    converge_reenqueue_sweep ms ms [] s1 sh1 (fun _ h => by cases h) (fun _ h => h)
      hfc1.1 hrem1 (fun m hm => ⟨(hfc1.2.2.2.2.1 m hm).1, (hall1 m hm).1, (hall1 m hm).2⟩) (fun _ h => by cases h)
  let sFin := run {} s1 sweepActs
  have hanc0Fin : isAncestor sFin.dag sh shFin = true :=
    isAncestor_trans htFin.dagWf (isAncestor_mono_prefix hfc1.1.dagWf hextFin.1 hanc1) hextFin.2.1
  refine ⟨n, sweepActs, shFin, hnorm, htFin, hremFin, hanc0Fin, fun m hm => ?_⟩
  have ⟨hmR, hmMain, _⟩ := hallFin m hm
  have hsetM : ReenqueueSettledAt sFin m shFin := hsetFin m (by simpa using hm)
  refine ⟨hmMain, by rw [hmMain], ?_⟩
  have ⟨hpd, _, hpm', hpch, hpkv, hpreq, hpls, _, _⟩ := doSyncPull_ready_props hremFin hmR
  apply doSyncReenqueueReverted_noop_of_settled (hpm'.trans hmMain) hpls
  intro r tL v eC hmem; rw [hpd] at hmem
  rcases hsetM r tL v eC hmem with h1 | h2 | h3 | h4
  · exact Or.inl (by rw [hpd]; exact h1)
  · exact Or.inr (Or.inl (by rw [hpd, hpreq]; exact h2))
  · exact Or.inr (Or.inr (Or.inl (by rw [hpkv]; exact h3)))
  · exact Or.inr (Or.inr (Or.inr (by rw [hpd, hpch, hpkv]; exact h4)))

end Multi
