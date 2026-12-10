import AigitFormal.Multi.ConvergeFairAux

/-!
# Multi-machine protocol: Fair Micro-Step Preservation (`ConvergeFairStep.lean`)

Proves that EVERY `TrunkMicroAct ms a` (`syncAsk`, `syncPull`, `syncComputeMerge`,
`syncPush _ la`, `syncAdvanceLocal`, `killSync`) preserves `FairClean s ms`, advances
`remote.shared` append-only, and never increases the lexicographic potential `fairPhi`.
-/

namespace Multi

/-- Which machine a `TrunkMicroAct` acts on. -/
def Act.notOn (m : MachineId) : Act → Prop
  | .syncAsk m0          => m0 ≠ m
  | .syncPull m0         => m0 ≠ m
  | .syncComputeMerge m0 => m0 ≠ m
  | .syncPush m0 _       => m0 ≠ m
  | .syncAdvanceLocal m0 => m0 ≠ m
  | .killSync m0         => m0 ≠ m
  | _                    => True

private theorem fairPhi_eq_of_same {s s' : State} {sh : CommitId} {ms : List MachineId}
    (hDag : s'.dag = s.dag) (hMain : ∀ m, (s'.machines m).main = (s.machines m).main)
    (hKv : ∀ m, (s'.machines m).knownVersions = (s.machines m).knownVersions) :
    fairPhi s' sh ms = fairPhi s sh ms := by
  unfold fairPhi unsyncedCount rollbackWork behindCount
  have hflt : ms.filter (fun m => !isAncestor s'.dag (s'.machines m).main sh) =
      ms.filter (fun m => !isAncestor s.dag (s.machines m).main sh) :=
    filter_congr_eq ms (fun m _ => by rw [hDag, hMain])
  have hbh : ms.filter (fun m => (s'.machines m).main != sh) =
      ms.filter (fun m => (s.machines m).main != sh) :=
    filter_congr_eq ms (fun m _ => by rw [hMain])
  rw [hflt, hbh]
  have hfl : ∀ (l : List MachineId) (a : Nat),
      l.foldl (fun acc m => acc + machineWork s'.dag sh (s'.machines m).main (s'.machines m).knownVersions) a =
      l.foldl (fun acc m => acc + machineWork s.dag sh (s.machines m).main (s.machines m).knownVersions) a := by
    intro l; induction l with
    | nil => intro _; rfl
    | cons x xs ih =>
      intro a; simp only [List.foldl_cons]
      have hx : machineWork s'.dag sh (s'.machines x).main (s'.machines x).knownVersions =
          machineWork s.dag sh (s.machines x).main (s.machines x).knownVersions := by
        rw [hDag, hMain x, hKv x]
      rw [hx]; exact ih _
  rw [hfl]

private theorem machineReady_of_eq {s s' : State} {m : MachineId}
    (hm : s'.machines m = s.machines m)
    (hsh : findRemoteSheet s'.remote.sheets m = findRemoteSheet s.remote.sheets m)
    (hr : machineReady s m ∧ (s.machines m).preLandBlocksRollback = false) :
    machineReady s' m ∧ (s'.machines m).preLandBlocksRollback = false :=
  ⟨⟨by rw [hm]; exact hr.1.1, by rw [hm]; exact hr.1.2.1, by rw [hm]; exact hr.1.2.2.1,
    fun rs hrs => by rw [hsh] at hrs; rw [hm]; exact hr.1.2.2.2 rs hrs⟩, by rw [hm]; exact hr.2⟩

private theorem inspectSelfSheet_sync (s : State) (m : MachineId) (ms : MachineState) :
    (inspectSelfSheet {} s m ms).1.sync = ms.sync := by
  unfold inspectSelfSheet
  cases findRemoteSheet s.remote.sheets m with
  | none => rfl
  | some rs => cases rs with
    | forgotten _ => rfl
    | active sh => dsimp only; split <;> rfl

theorem trunkMicroAct_notOn_other {s : State} {ms : List MachineId} {m : MachineId} {a : Act}
    (ha : TrunkMicroAct ms a) (hnot : a.notOn m) :
    (step {} s a).machines m = s.machines m := by
  rcases ha with ⟨m0, _, rfl | rfl | rfl | ⟨la, rfl⟩ | rfl | rfl⟩
  · have hne : m ≠ m0 := Ne.symm hnot
    unfold step doSyncAsk; dsimp only
    split; · rfl
    exact updMachine_other hne
  · have hne : m ≠ m0 := Ne.symm hnot
    unfold step doSyncPull; dsimp only
    split; · rfl
    split; · exact updMachine_other hne
    exact updMachine_other hne
  · exact (doSyncComputeMerge_other (Ne.symm hnot)).1
  · have hne : m ≠ m0 := Ne.symm hnot
    unfold step doSyncPush; dsimp only
    split; · rfl
    split; · exact updMachine_other hne
    split <;> exact updMachine_other hne
  · have hne : m ≠ m0 := Ne.symm hnot
    unfold step doSyncAdvanceLocal; dsimp only
    split; · rfl
    cases (s.machines m0).sync.lastShared with
    | none => rfl
    | some sh =>
      simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
      unfold kernelAdvanceShared; dsimp only
      split; · rfl
      exact updMachine_other hne
  · exact updMachine_other (Ne.symm hnot)

theorem fairClean_step_push {s : State} {ms : List MachineId} {m0 : MachineId}
    (hfc : FairClean s ms) (hm0 : m0 ∈ ms) (la : Bool) {sh : CommitId} (hrem : s.remote.shared = some sh) :
    let s' := doSyncPush {} s m0 la
    FairClean s' ms ∧ ∃ sh', s'.remote.shared = some sh' ∧
      isAncestor s'.dag sh sh' = true ∧ lexLe (fairPhi s' sh' ms) (fairPhi s sh ms) ∧
      (sh' ≠ sh → lexLt (fairPhi s' sh' ms) (fairPhi s sh ms)) := by
  rcases hfc with ⟨ht, hud, hsmk, hppv, hready, hnoHum⟩
  have ht' : TrunkInv (doSyncPush {} s m0 la) := step_trunkInv ht (a := .syncPush m0 la) rfl
  have hm0R := hready m0 hm0
  rcases hm0R.1 with ⟨hon, hnf, hnd, hself⟩
  rcases inspectSelfSheet_of_ready hself with ⟨hinOk, hinMain, _, hinKv, hinOn, hinFg, hinDup, hinSite, hinPlb⟩
  let s' := doSyncPush {} s m0 la
  have hs'Dag : s'.dag = s.dag := by
    dsimp only [s']; unfold doSyncPush
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hinOk]
    split <;> rfl
  have hs'Main : ∀ m, (s'.machines m).main = (s.machines m).main := fun m => by
    dsimp only [s']; unfold doSyncPush
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hinOk]
    by_cases heq : m = m0
    · subst heq; split <;> simp [updMachine_same, hinMain]
    · split <;> simp [updMachine_other heq]
  have hs'Kv : ∀ m, (s'.machines m).knownVersions = (s.machines m).knownVersions := fun m => by
    dsimp only [s']; unfold doSyncPush
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hinOk]
    by_cases heq : m = m0
    · subst heq; split <;> simp [updMachine_same, hinKv]
    · split <;> simp [updMachine_other heq]
  have hs'Ready : ∀ m ∈ ms, machineReady s' m ∧ (s'.machines m).preLandBlocksRollback = false := by
    intro m hm; dsimp only [s']; unfold doSyncPush
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hinOk]
    by_cases heq : m = m0
    · subst heq
      split
      · refine ⟨⟨by simp [updMachine_same, hinOn, hon], by simp [updMachine_same, hinFg, hnf],
          by simp [updMachine_same, hinDup, hnd], fun rs hrs => ?_⟩,
          by simp [updMachine_same, hinPlb, hm0R.2]⟩
        rw [findRemoteSheet_upsert_same] at hrs; injection hrs with h; subst h
        exact ⟨_, rfl, by unfold buildStatusSheetAt; simp [updMachine_same, hinSite]⟩
      · refine ⟨⟨by simp [updMachine_same, hinOn, hon], by simp [updMachine_same, hinFg, hnf],
          by simp [updMachine_same, hinDup, hnd], fun rs hrs => by
            simp only [updMachine_same, hinSite]; exact hself rs hrs⟩,
          by simp [updMachine_same, hinPlb, hm0R.2]⟩
    · have hmR := hready m hm
      split
      · exact machineReady_of_eq (updMachine_other heq) (findRemoteSheet_upsert_other s.remote.sheets _ heq) hmR
      · exact machineReady_of_eq (updMachine_other heq) rfl hmR
  have hs'Pm0 : (s'.machines m0).sync.pendingMerge = none := by
    dsimp only [s']; unfold doSyncPush
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hinOk]
    split <;> simp [updMachine_same]
  have hs'Other : ∀ m, m ≠ m0 → s'.machines m = s.machines m := fun m hne => by
    dsimp only [s']; unfold doSyncPush
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hinOk]
    split <;> simp [updMachine_other hne]
  have hshOut :
      (s'.remote.shared = some sh ∧
        ((s'.machines m0).sync.lastShared = (s.machines m0).sync.lastShared ∨
         (s'.machines m0).sync.lastShared = some sh ∨
         (s'.machines m0).sync.lastShared = none)) ∨
      (∃ t, s'.remote.shared = some t ∧ t ≠ sh ∧ isAncestor s.dag sh t = true ∧
        ((s'.machines m0).sync.lastShared = some t ∨ (s'.machines m0).sync.lastShared = none) ∧
        isAncestor s.dag (s.machines m0).main t = true ∧
        isAncestor s.dag (s.machines m0).main sh = false ∧
        (∀ c, isAncestor s.dag c t = true → isAncestor s.dag c sh = false →
          isAncestor s.dag c (s.machines m0).main = true ∨ (parentsOf s.dag c).length ≠ 1)) := by
    dsimp only [s']; unfold doSyncPush
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hinOk]
    cases hpt : pushTargetOf s m0 with
    | none => left; split <;> simp [hrem, updMachine_same]
    | some t =>
      simp only [hrem]
      by_cases hff : isAncestor s.dag sh t = true
      · simp only [hff, ↓reduceIte]
        by_cases hteq : t = sh
        · subst hteq; left
          refine ⟨by split <;> rfl, ?_⟩
          split <;> (simp only [updMachine_same]; cases la <;> simp)
        · right; refine ⟨t, by split <;> rfl, hteq, hff,
            by split <;> (simp only [updMachine_same]; cases la <;> simp), ?_, ?_, ?_⟩
          · unfold pushTargetOf at hpt; dsimp only at hpt
            cases hpm : (s.machines m0).sync.pendingMerge with
            | some mc => rw [hpm] at hpt; injection hpt with h; rw [h] at hpm; exact (hppv m0 t sh hrem hpm hff hteq).1
            | none =>
              rw [hpm] at hpt
              cases hls : (s.machines m0).sync.lastShared with
              | none => rw [hls] at hpt; injection hpt with h; subst h; exact isAncestor_refl _ _
              | some sh0 =>
                rw [hls] at hpt; dsimp only at hpt; split at hpt
                · injection hpt with h; subst h; exact isAncestor_refl _ _
                · cases hpt
          · unfold pushTargetOf at hpt; dsimp only at hpt
            cases hpm : (s.machines m0).sync.pendingMerge with
            | some mc => rw [hpm] at hpt; injection hpt with h; rw [h] at hpm; exact (hppv m0 t sh hrem hpm hff hteq).2
            | none =>
              rw [hpm] at hpt
              cases hls : (s.machines m0).sync.lastShared with
              | none =>
                rw [hls] at hpt; injection hpt with h; subst h
                cases h0 : isAncestor s.dag (s.machines m0).main sh; rfl
                exact absurd (isAncestor_antisymm ht.dagWf hff h0) (Ne.symm hteq)
              | some sh0 =>
                rw [hls] at hpt; dsimp only at hpt; split at hpt
                · injection hpt with h; subst h
                  cases h0 : isAncestor s.dag (s.machines m0).main sh; rfl
                  exact absurd (isAncestor_antisymm ht.dagWf hff h0) (Ne.symm hteq)
                · cases hpt
          · intro c hct hcNotSh
            unfold pushTargetOf at hpt; dsimp only at hpt
            cases hpm : (s.machines m0).sync.pendingMerge with
            | some mc =>
              rw [hpm] at hpt; injection hpt with h; rw [h] at hpm
              rcases ht.pendingMergeShape m0 t sh hrem hpm with hancM | ⟨sh0, oldM, hpars, hsh0, holdM, _⟩
              · exact Or.inl (isAncestor_trans ht.dagWf hct hancM)
              · rcases isAncestor_cases ht.dagWf hct with rfl | ⟨q, hq, hcq⟩
                · exact Or.inr (by simp [hpars])
                · rw [hpars] at hq; simp only [List.mem_cons, List.not_mem_nil, or_false] at hq
                  rcases hq with hq' | hq'
                  · subst hq'; exfalso; rw [isAncestor_trans ht.dagWf hcq hsh0] at hcNotSh; cases hcNotSh
                  · subst hq'; exact Or.inl (isAncestor_trans ht.dagWf hcq holdM)
            | none =>
              rw [hpm] at hpt
              cases hls : (s.machines m0).sync.lastShared with
              | none => rw [hls] at hpt; injection hpt with h; subst h; exact Or.inl hct
              | some sh0 =>
                rw [hls] at hpt; dsimp only at hpt; split at hpt
                · injection hpt with h; subst h; exact Or.inl hct
                · cases hpt
      · simp only [Bool.eq_false_iff.mpr hff, Bool.false_eq_true, ↓reduceIte]
        left; split <;> simp [updMachine_same]
  rcases hshOut with ⟨hrem', hls0Case⟩ | ⟨t, hrem', htne, hshT, hls0Case, hm0T, hm0NotSh, hcFromT⟩
  · have hud' : UnsharedDisjoint s' := fun r m1 m2 c hr hne h1 h2 => by
      rw [hrem'] at hr; injection hr with h; subst h; rw [hs'Dag] at h1 h2 ⊢; rw [hs'Main] at h1 h2
      exact hud sh m1 m2 c hrem hne h1 h2
    have hsmk' : SharedMainKnown s' := fun m r shX c hr hls h1 h2 => by
      rw [hrem'] at hr; injection hr with h; subst h; rw [hs'Dag] at h1 h2 ⊢; rw [hs'Main] at h1
      by_cases heq : m = m0
      · subst heq
        rcases hls0Case with hsame | hshEq | hnone
        · rw [hsame] at hls; exact hsmk m sh shX c hrem hls h1 h2
        · rw [hshEq] at hls; injection hls with h; subst h; exact h2
        · rw [hnone] at hls; cases hls
      · rw [hs'Other m heq] at hls; exact hsmk m sh shX c hrem hls h1 h2
    have hppv' : PendingPushValid s' := fun m mc r hr hpm hanc hne => by
      rw [hrem'] at hr; injection hr with h; subst h; rw [hs'Dag] at hanc ⊢; rw [hs'Main]
      by_cases heq : m = m0
      · subst heq; rw [hs'Pm0] at hpm; cases hpm
      · rw [hs'Other m heq] at hpm; exact hppv m mc sh hrem hpm hanc hne
    have hnoHum' : ∀ r, s'.remote.shared = some r → ∀ m ∈ ms,
        hasHumanCommitInSegment s'.dag (mergeBase s'.dag r (s'.machines m).main) (s'.machines m).main = false := by
      intro r hr m hm; rw [hrem'] at hr; injection hr with h; subst h
      rw [hs'Dag, hs'Main]; exact hnoHum sh hrem m hm
    have hphiEq := fairPhi_eq_of_same (sh := sh) (ms := ms) hs'Dag hs'Main hs'Kv
    exact ⟨⟨ht', hud', hsmk', hppv', hs'Ready, hnoHum'⟩, sh, hrem', isAncestor_refl _ sh,
      by rw [hphiEq]; exact lexLe_refl _, fun hne => absurd rfl hne⟩
  · have hnoOtherC : ∀ m1 c, m1 ≠ m0 → isAncestor s.dag c (s.machines m1).main = true →
        isAncestor s.dag c t = true → isAncestor s.dag c sh = true := by
      intro m1 c hne h1 hct
      cases h0 : isAncestor s.dag c sh
      · exfalso
        rcases hcFromT c hct h0 with hcM0 | hparNe1
        · rw [hud sh m0 m1 c hrem hne.symm hcM0 h1] at h0; cases h0
        · exact hparNe1 (ht.unsharedMainSingleParent m1 c sh hrem h1 h0)
      · rfl
    have hud' : UnsharedDisjoint s' := fun r m1 m2 c hr hne h1 h2 => by
      rw [hrem'] at hr; injection hr with h; subst h; rw [hs'Dag] at h1 h2 ⊢; rw [hs'Main] at h1 h2
      exact isAncestor_trans ht.dagWf (hud sh m1 m2 c hrem hne h1 h2) hshT
    have hsmk' : SharedMainKnown s' := fun m r shX c hr hls h1 h2 => by
      rw [hrem'] at hr; injection hr with h; subst h; rw [hs'Dag] at h1 h2 ⊢; rw [hs'Main] at h1
      by_cases heq : m = m0
      · subst heq
        rcases hls0Case with hte | hnone
        · rw [hte] at hls; injection hls with h; subst h; exact h2
        · rw [hnone] at hls; cases hls
      · rw [hs'Other m heq] at hls
        exact hsmk m sh shX c hrem hls h1 (hnoOtherC m c heq h1 h2)
    have hppv' : PendingPushValid s' := fun m mc r hr hpm hanc hne => by
      rw [hrem'] at hr; injection hr with h; subst h; rw [hs'Dag] at hanc ⊢; rw [hs'Main]
      by_cases heq : m = m0
      · subst heq; rw [hs'Pm0] at hpm; cases hpm
      · rw [hs'Other m heq] at hpm
        have hshMc : isAncestor s.dag sh mc = true := isAncestor_trans ht.dagWf hshT hanc
        have hmcNeSh : mc ≠ sh := fun h => by
          subst h; exact hne (isAncestor_antisymm ht.dagWf hshT hanc)
        have ⟨ha, hb⟩ := hppv m mc sh hrem hpm hshMc hmcNeSh
        refine ⟨ha, ?_⟩
        cases h0 : isAncestor s.dag (s.machines m).main t; rfl
        rw [hnoOtherC m _ heq (isAncestor_refl _ _) h0] at hb; cases hb
    have hnoHum' : ∀ r, s'.remote.shared = some r → ∀ m ∈ ms,
        hasHumanCommitInSegment s'.dag (mergeBase s'.dag r (s'.machines m).main) (s'.machines m).main = false := by
      intro r hr m hm; rw [hrem'] at hr; injection hr with h; subst h
      exact hasHumanCommitInSegment_preserved_on_shared_advance ht ht'
        (by rw [hs'Dag]; exact ⟨Nat.le_refl _, fun _ _ => rfl⟩)
        hrem hrem' (by rw [hs'Dag]; exact hshT) (hs'Main m) (hnoHum sh hrem m hm)
    have hunsLt : unsyncedCount s' t ms < unsyncedCount s sh ms := by
      unfold unsyncedCount
      refine filter_length_lt_of_imp hm0 (by simp [hm0NotSh])
        (by rw [hs'Dag, hs'Main]; simp [hm0T]) (fun x _ hx => ?_)
      rw [hs'Dag, hs'Main] at hx
      cases h0 : isAncestor s.dag (s.machines x).main sh
      · rfl
      · rw [isAncestor_trans ht.dagWf h0 hshT] at hx; simp at hx
    exact ⟨⟨ht', hud', hsmk', hppv', hs'Ready, hnoHum'⟩, t, hrem', by rw [hs'Dag]; exact hshT,
      Or.inr (Or.inl hunsLt), fun _ => Or.inl hunsLt⟩

/-- Every `TrunkMicroAct ms a` preserves `FairClean s ms`, advances `remote.shared` append-only,
and never increases `fairPhi`. -/
theorem trunkMicroAct_step {s : State} {ms : List MachineId} {a : Act}
    (hfc : FairClean s ms) (ha : TrunkMicroAct ms a) {sh : CommitId} (hrem : s.remote.shared = some sh) :
    let s' := step {} s a
    FairClean s' ms ∧ ∃ sh', s'.remote.shared = some sh' ∧
      isAncestor s'.dag sh sh' = true ∧ lexLe (fairPhi s' sh' ms) (fairPhi s sh ms) ∧
      (sh' ≠ sh → lexLt (fairPhi s' sh' ms) (fairPhi s sh ms)) := by
  rcases ha with ⟨m0, hm0, rfl | rfl | rfl | ⟨la, rfl⟩ | rfl | rfl⟩
  · -- `syncAsk m0`
    rcases hfc with ⟨ht, hud, hsmk, hppv, hready, hnoHum⟩
    have ht' := step_trunkInv ht (a := .syncAsk m0) rfl
    have hm0R := hready m0 hm0
    rcases hm0R.1 with ⟨hon, hnf, hnd, hself⟩
    rcases inspectSelfSheet_of_ready hself with ⟨_, hinMain, _, hinKv, hinOn, hinFg, hinDup, hinSite, hinPlb⟩
    have hinSync := inspectSelfSheet_sync s m0 (s.machines m0)
    let s' := doSyncAsk {} s m0
    have hDag : s'.dag = s.dag := by
      dsimp only [s']; unfold doSyncAsk
      simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte]
    have hRem : s'.remote = s.remote := by
      dsimp only [s']; unfold doSyncAsk
      simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte]
    have hOth : ∀ m, m ≠ m0 → s'.machines m = s.machines m := fun m hne => by
      dsimp only [s']; unfold doSyncAsk
      simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte]
      exact updMachine_other hne
    have hMain : ∀ m, (s'.machines m).main = (s.machines m).main := fun m => by
      by_cases heq : m = m0
      · subst heq; dsimp only [s']; unfold doSyncAsk
        simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, updMachine_same, hinMain]
      · rw [hOth m heq]
    have hKv : ∀ m, (s'.machines m).knownVersions = (s.machines m).knownVersions := fun m => by
      by_cases heq : m = m0
      · subst heq; dsimp only [s']; unfold doSyncAsk
        simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, updMachine_same, hinKv]
      · rw [hOth m heq]
    have hSync : ∀ m, (s'.machines m).sync = (s.machines m).sync := fun m => by
      by_cases heq : m = m0
      · subst heq; dsimp only [s']; unfold doSyncAsk
        simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, updMachine_same, hinSync]
      · rw [hOth m heq]
    have hready' : ∀ m ∈ ms, machineReady s' m ∧ (s'.machines m).preLandBlocksRollback = false := by
      intro m hm; by_cases heq : m = m0
      · subst heq; dsimp only [s']; unfold doSyncAsk
        simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte]
        exact ⟨⟨by simp [updMachine_same, hinOn, hon], by simp [updMachine_same, hinFg, hnf],
          by simp [updMachine_same, hinDup, hnd],
          fun rs hrs => by simp only [updMachine_same, hinSite]; exact hself rs hrs⟩,
          by simp [updMachine_same, hinPlb, hm0R.2]⟩
      · exact machineReady_of_eq (hOth m heq) (by rw [hRem]) (hready m hm)
    have hphiEq := fairPhi_eq_of_same (sh := sh) (ms := ms) hDag hMain hKv
    change FairClean s' ms ∧ ∃ sh', s'.remote.shared = some sh' ∧ isAncestor s'.dag sh sh' = true ∧
      lexLe (fairPhi s' sh' ms) (fairPhi s sh ms) ∧ (sh' ≠ sh → lexLt (fairPhi s' sh' ms) (fairPhi s sh ms))
    exact ⟨⟨ht', fun r m1 m2 c hr hne h1 h2 => by rw [hRem] at hr; rw [hDag] at h1 h2 ⊢; rw [hMain] at h1 h2; exact hud r m1 m2 c hr hne h1 h2,
      fun m r shX c hr hls h1 h2 => by rw [hRem] at hr; rw [hSync] at hls; rw [hDag] at h1 h2 ⊢; rw [hMain] at h1; exact hsmk m r shX c hr hls h1 h2,
      fun m mc r hr hpm hanc hne => by rw [hRem] at hr; rw [hSync] at hpm; rw [hDag] at hanc ⊢; rw [hMain]; exact hppv m mc r hr hpm hanc hne,
      hready', fun r hr m hm => by rw [hRem] at hr; rw [hDag, hMain]; exact hnoHum r hr m hm⟩,
      sh, by rw [hRem, hrem], isAncestor_refl _ sh, by rw [hphiEq]; exact lexLe_refl _, fun hne => absurd rfl hne⟩
  · -- `syncPull m0`
    rcases hfc with ⟨ht, hud, hsmk, hppv, hready, hnoHum⟩
    have ht' := step_trunkInv ht (a := .syncPull m0) rfl
    have hm0R := hready m0 hm0
    rcases hm0R.1 with ⟨hon, hnf, hnd, hself⟩
    rcases inspectSelfSheet_of_ready hself with ⟨hinOk, hinMain, _, hinKv, hinOn, hinFg, hinDup, hinSite, hinPlb⟩
    have hinSync := inspectSelfSheet_sync s m0 (s.machines m0)
    let s' := doSyncPull {} s m0
    have hs'Eq : s'.dag = s.dag ∧ s'.remote = s.remote ∧
        (∀ m, (s'.machines m).main = (s.machines m).main) ∧
        (∀ m, (s'.machines m).knownVersions = (s.machines m).knownVersions) ∧
        (s'.machines m0).sync.lastShared = some sh ∧
        (∀ m mc, (s'.machines m).sync.pendingMerge = some mc → (s.machines m).sync.pendingMerge = some mc) ∧
        (∀ m, m ≠ m0 → s'.machines m = s.machines m) := by
      dsimp only [s']; unfold doSyncPull
      simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hinOk]
      refine ⟨trivial, trivial, fun m => ?_, fun m => ?_, by simp [updMachine_same, hrem], fun m mc hpm => ?_,
        fun m hne => updMachine_other hne⟩
      · by_cases heq : m = m0; subst heq; simp [updMachine_same, hinMain]; simp [updMachine_other heq]
      · by_cases heq : m = m0; subst heq; simp [updMachine_same, hinKv]; simp [updMachine_other heq]
      · by_cases heq : m = m0
        · subst heq; simp only [updMachine_same] at hpm
          split at hpm; · cases hpm
          rwa [hinSync] at hpm
        · rwa [updMachine_other heq] at hpm
    rcases hs'Eq with ⟨hDag, hRem, hMain, hKv, hLs0, hPmAll, hOth⟩
    have hrem' : s'.remote.shared = some sh := by rw [hRem, hrem]
    have hready' : ∀ m ∈ ms, machineReady s' m ∧ (s'.machines m).preLandBlocksRollback = false := by
      intro m hm; by_cases heq : m = m0
      · subst heq; dsimp only [s']; unfold doSyncPull
        simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hinOk]
        exact ⟨⟨by simp [updMachine_same, hinOn, hon], by simp [updMachine_same, hinFg, hnf],
          by simp [updMachine_same, hinDup, hnd],
          fun rs hrs => by simp only [updMachine_same, hinSite]; exact hself rs hrs⟩,
          by simp [updMachine_same, hinPlb, hm0R.2]⟩
      · exact machineReady_of_eq (hOth m heq) (by rw [hRem]) (hready m hm)
    have hphiEq := fairPhi_eq_of_same (sh := sh) (ms := ms) hDag hMain hKv
    change FairClean s' ms ∧ ∃ sh', s'.remote.shared = some sh' ∧ isAncestor s'.dag sh sh' = true ∧
      lexLe (fairPhi s' sh' ms) (fairPhi s sh ms) ∧ (sh' ≠ sh → lexLt (fairPhi s' sh' ms) (fairPhi s sh ms))
    refine ⟨⟨ht', fun r m1 m2 c hr hne h1 h2 => by rw [hRem] at hr; rw [hDag] at h1 h2 ⊢; rw [hMain] at h1 h2; exact hud r m1 m2 c hr hne h1 h2,
      fun m r shX c hr hls h1 h2 => by
        rw [hRem] at hr; rw [hDag] at h1 h2 ⊢; rw [hMain] at h1
        by_cases heq : m = m0
        · subst heq; rw [hrem] at hr; injection hr with h1'; subst h1'
          rw [hLs0] at hls; injection hls with h2'; subst h2'; exact h2
        · rw [hOth m heq] at hls; exact hsmk m r shX c hr hls h1 h2,
      fun m mc r hr hpm hanc hne => by
        rw [hRem] at hr; rw [hDag] at hanc ⊢; rw [hMain]; exact hppv m mc r hr (hPmAll m mc hpm) hanc hne,
      hready', fun r hr m hm => by rw [hRem] at hr; rw [hDag, hMain]; exact hnoHum r hr m hm⟩,
      sh, hrem', isAncestor_refl _ sh, by rw [hphiEq]; exact lexLe_refl _, fun hne => absurd rfl hne⟩
  · have ⟨hfc', hrem', hle⟩ := fairClean_step_computeMerge hfc hm0 hrem
    exact ⟨hfc', sh, hrem', isAncestor_refl _ sh, hle, fun hne => absurd rfl hne⟩
  · exact fairClean_step_push hfc hm0 la hrem
  · -- `syncAdvanceLocal m0`
    rcases hfc with ⟨ht, hud, hsmk, hppv, hready, hnoHum⟩
    have hm0R := hready m0 hm0
    have hnf0 := hm0R.1.2.1; have hnd0 := hm0R.1.2.2.1
    cases hls0 : (s.machines m0).sync.lastShared with
    | none =>
      have heq : step {} s (.syncAdvanceLocal m0) = s := by
        unfold step doSyncAdvanceLocal; simp only [hnf0, hnd0, hls0, Bool.or_false, Bool.false_eq_true, ↓reduceIte]
      rw [heq]; exact ⟨⟨ht, hud, hsmk, hppv, hready, hnoHum⟩, sh, hrem, isAncestor_refl _ sh, lexLe_refl _, fun hne => absurd rfl hne⟩
    | some sh0 =>
      by_cases hskip : ((s.machines m0).main == sh0 || !isAncestor s.dag (s.machines m0).main sh0) = true
      · have heq : step {} s (.syncAdvanceLocal m0) = s := by
          unfold step doSyncAdvanceLocal kernelAdvanceShared
          simp only [hnf0, hnd0, hls0, Bool.or_false, Bool.false_and, Bool.false_eq_true, ↓reduceIte, hskip]
        rw [heq]; exact ⟨⟨ht, hud, hsmk, hppv, hready, hnoHum⟩, sh, hrem, isAncestor_refl _ sh, lexLe_refl _, fun hne => absurd rfl hne⟩
      · have hskipF : ((s.machines m0).main == sh0 || !isAncestor s.dag (s.machines m0).main sh0) = false :=
          Bool.eq_false_iff.mpr hskip
        rw [Bool.or_eq_false_iff, Bool.not_eq_false'] at hskipF
        have hm0NeSh0 : (s.machines m0).main ≠ sh0 := beq_eq_false_iff_ne.mp hskipF.1
        have hm0AncSh0 : isAncestor s.dag (s.machines m0).main sh0 = true := hskipF.2
        have hsh0AncSh : isAncestor s.dag sh0 sh = true := ht.lastSharedAnc m0 sh0 sh hrem hls0
        have hm0AncSh : isAncestor s.dag (s.machines m0).main sh = true := isAncestor_trans ht.dagWf hm0AncSh0 hsh0AncSh
        have hm0NeSh : (s.machines m0).main ≠ sh := fun heq => by
          subst heq; exact hm0NeSh0 (isAncestor_antisymm ht.dagWf hm0AncSh0 hsh0AncSh)
        let s' := step {} s (.syncAdvanceLocal m0)
        have ht' := step_trunkInv ht (a := .syncAdvanceLocal m0) rfl
        have hs'Eq : s' = { s with machines := updMachine s.machines m0 (reconcileChangesOnMain {} s.dag { s.machines m0 with main := sh0 }) } := by
          dsimp only [s']; unfold step doSyncAdvanceLocal kernelAdvanceShared
          simp only [hnf0, hnd0, hls0, Bool.or_false, Bool.false_and, hskipF.1, hskipF.2,
            Bool.not_true, Bool.false_eq_true, ↓reduceIte]
        have hMain0 : (s'.machines m0).main = sh0 := by rw [hs'Eq]; simp [updMachine_same, reconcileChangesOnMain]
        have hOth : ∀ m, m ≠ m0 → s'.machines m = s.machines m := fun m hne => by rw [hs'Eq]; simp [updMachine_other hne]
        have hDag : s'.dag = s.dag := by rw [hs'Eq]
        have hRem : s'.remote = s.remote := by rw [hs'Eq]
        have hready' : ∀ m ∈ ms, machineReady s' m ∧ (s'.machines m).preLandBlocksRollback = false := by
          intro m hm; by_cases heq : m = m0
          · subst heq; rw [hs'Eq]
            exact ⟨⟨by simp [updMachine_same, reconcileChangesOnMain, hm0R.1.1],
              by simp [updMachine_same, reconcileChangesOnMain, hnf0],
              by simp [updMachine_same, reconcileChangesOnMain, hnd0],
              fun rs hrs => by simp only [updMachine_same, reconcileChangesOnMain]; exact hm0R.1.2.2.2 rs hrs⟩,
              by simp [updMachine_same, reconcileChangesOnMain, hm0R.2]⟩
          · exact machineReady_of_eq (hOth m heq) (by rw [hRem]) (hready m hm)
        have hud' : UnsharedDisjoint s' := fun r m1 m2 c hr hne h1 h2 => by
          rw [hRem] at hr; rw [hDag] at h1 h2 ⊢
          have hrEq : r = sh := by rw [hrem] at hr; injection hr with h; exact h.symm
          subst hrEq
          by_cases h10 : m1 = m0
          · subst h10; rw [hMain0] at h1; exact isAncestor_trans ht.dagWf h1 hsh0AncSh
          · by_cases h20 : m2 = m0
            · subst h20; rw [hMain0] at h2; exact isAncestor_trans ht.dagWf h2 hsh0AncSh
            · rw [hOth m1 h10] at h1; rw [hOth m2 h20] at h2; exact hud r m1 m2 c hrem hne h1 h2
        have hsmk' : SharedMainKnown s' := fun m r shX c hr hls h1 h2 => by
          rw [hRem] at hr; rw [hDag] at h1 h2 ⊢
          by_cases heq : m = m0
          · subst heq; rw [hMain0] at h1
            have hlsEq : (s'.machines m).sync.lastShared = some sh0 := by
              rw [hs'Eq]; simp [updMachine_same, reconcileChangesOnMain, hls0]
            rw [hlsEq] at hls; injection hls with h; subst h; exact h1
          · rw [hOth m heq] at hls h1; exact hsmk m r shX c hr hls h1 h2
        have hppv' : PendingPushValid s' := fun m mc r hr hpm hanc hne => by
          rw [hRem] at hr; rw [hDag] at hanc ⊢
          by_cases heq : m = m0
          · subst heq
            have hpmS : (s.machines m).sync.pendingMerge = some mc := by
              rw [hs'Eq] at hpm; simp only [updMachine_same, reconcileChangesOnMain] at hpm; exact hpm
            have hrEq : r = sh := by rw [hrem] at hr; injection hr with h; exact h.symm
            subst hrEq; rw [(hppv m mc r hrem hpmS hanc hne).2] at hm0AncSh; cases hm0AncSh
          · rw [hOth m heq] at hpm ⊢; exact hppv m mc r hr hpm hanc hne
        have hnoHum' : ∀ r, s'.remote.shared = some r → ∀ m ∈ ms,
            hasHumanCommitInSegment s'.dag (mergeBase s'.dag r (s'.machines m).main) (s'.machines m).main = false := by
          intro r hr m hm; rw [hRem] at hr; rw [hDag]
          have hrEq : r = sh := by rw [hrem] at hr; injection hr with h; exact h.symm
          subst hrEq
          by_cases heq : m = m0
          · subst heq; rw [hMain0]
            have hmb : mergeBase s.dag r sh0 = sh0 := by
              have hsp := singleParent_mergeBase ht.dagWf sh0
                (ht.zeroAnc r (ht.sharedLt r hrem)) (ht.zeroAnc sh0 (ht.lastSharedLt m sh0 hls0))
                (fun c hc1 hc2 => by rw [isAncestor_trans ht.dagWf hc1 hsh0AncSh] at hc2; cases hc2)
              exact isAncestor_antisymm ht.dagWf hsp.2.2.1 ((hsp.2.2.2.1 sh0 (isAncestor_refl _ _)).mp hsh0AncSh)
            rw [hmb]; unfold hasHumanCommitInSegment; rw [Bool.eq_false_iff]; intro h0
            rw [List.any_eq_true] at h0; rcases h0 with ⟨c, hcR, hcond⟩
            rw [(mem_reachSet ht.dagWf).mp hcR] at hcond; simp at hcond
          · rw [hOth m heq]; exact hnoHum r hrem m hm
        have hflt : ms.filter (fun m => !isAncestor s'.dag (s'.machines m).main sh) =
            ms.filter (fun m => !isAncestor s.dag (s.machines m).main sh) :=
          filter_congr_eq ms (fun m _ => by
            by_cases heq : m = m0
            · subst heq; rw [hDag, hMain0, hsh0AncSh, hm0AncSh]
            · rw [hDag, hOth m heq])
        have hrwEq : rollbackWork s' sh ms = rollbackWork s sh ms := by
          unfold rollbackWork; rw [hflt]
          have hfl : ∀ (l : List MachineId) (a : Nat), (∀ x ∈ l, x ≠ m0) →
              l.foldl (fun acc m => acc + machineWork s'.dag sh (s'.machines m).main (s'.machines m).knownVersions) a =
              l.foldl (fun acc m => acc + machineWork s.dag sh (s.machines m).main (s.machines m).knownVersions) a := by
            intro l; induction l with
            | nil => intro _ _; rfl
            | cons x xs ih =>
              intro a hne; simp only [List.foldl_cons]
              have hx : machineWork s'.dag sh (s'.machines x).main (s'.machines x).knownVersions =
                  machineWork s.dag sh (s.machines x).main (s.machines x).knownVersions := by
                rw [hDag, hOth x (hne x (List.Mem.head _))]
              rw [hx]; exact ih _ (fun y hy => hne y (List.Mem.tail _ hy))
          exact hfl _ 0 (fun x hx heq => by
            subst heq; rw [List.mem_filter] at hx; simp [hm0AncSh] at hx)
        have hbhLe : behindCount s' sh ms ≤ behindCount s sh ms := by
          unfold behindCount; refine filter_length_le_of_imp ms (fun x _ hx => ?_)
          by_cases heq : x = m0
          · subst heq; exact bne_iff_ne.mpr hm0NeSh
          · rwa [hOth x heq] at hx
        have hle : lexLe (fairPhi s' sh ms) (fairPhi s sh ms) := by
          by_cases heqb : behindCount s' sh ms = behindCount s sh ms
          · exact Or.inl (by unfold fairPhi unsyncedCount; rw [hflt, hrwEq, heqb])
          · exact Or.inr (Or.inr ⟨by unfold fairPhi unsyncedCount; rw [hflt],
              Or.inr ⟨hrwEq, Nat.lt_of_le_of_ne hbhLe heqb⟩⟩)
        exact ⟨⟨ht', hud', hsmk', hppv', hready', hnoHum'⟩, sh, by rw [hRem, hrem], isAncestor_refl _ sh, hle, fun hne => absurd rfl hne⟩
  · -- `killSync m0`
    rcases hfc with ⟨ht, hud, hsmk, hppv, hready, hnoHum⟩
    have ht' := step_trunkInv ht (a := .killSync m0) rfl
    let s' := step {} s (.killSync m0)
    have hMain : ∀ m, (s'.machines m).main = (s.machines m).main := fun m => by
      dsimp only [s']; unfold step doKillSync
      by_cases heq : m = m0; subst heq; simp [updMachine_same]; simp [updMachine_other heq]
    have hKv : ∀ m, (s'.machines m).knownVersions = (s.machines m).knownVersions := fun m => by
      dsimp only [s']; unfold step doKillSync
      by_cases heq : m = m0; subst heq; simp [updMachine_same]; simp [updMachine_other heq]
    have hOth : ∀ m, m ≠ m0 → s'.machines m = s.machines m := fun m hne => by
      dsimp only [s']; unfold step doKillSync; exact updMachine_other hne
    have hready' : ∀ m ∈ ms, machineReady s' m ∧ (s'.machines m).preLandBlocksRollback = false := by
      intro m hm; have hmR := hready m hm
      by_cases heq : m = m0
      · subst heq; dsimp only [s']; unfold step doKillSync
        exact ⟨⟨by simp [updMachine_same, hmR.1.1], by simp [updMachine_same, hmR.1.2.1],
          by simp [updMachine_same, hmR.1.2.2.1],
          fun rs hrs => by simp only [updMachine_same]; exact hmR.1.2.2.2 rs hrs⟩,
          by simp [updMachine_same, hmR.2]⟩
      · exact machineReady_of_eq (hOth m heq) rfl hmR
    have hphiEq := fairPhi_eq_of_same (s := s) (s' := s') (sh := sh) (ms := ms) rfl hMain hKv
    refine ⟨⟨ht', fun r m1 m2 c hr hne h1 h2 => by rw [hMain] at h1 h2; exact hud r m1 m2 c hr hne h1 h2,
      fun m r shX c hr hls h1 h2 => by
        by_cases heq : m = m0
        · subst heq; change ((doKillSync s m).machines m).sync.lastShared = some shX at hls
          unfold doKillSync at hls; simp [updMachine_same, SyncTmp.empty] at hls
        · rw [hOth m heq] at hls h1; exact hsmk m r shX c hr hls h1 h2,
      fun m mc r hr hpm hanc hne => by
        by_cases heq : m = m0
        · subst heq; change ((doKillSync s m).machines m).sync.pendingMerge = some mc at hpm
          unfold doKillSync at hpm; simp [updMachine_same, SyncTmp.empty] at hpm
        · rw [hOth m heq] at hpm ⊢; exact hppv m mc r hr hpm hanc hne,
      hready', fun r hr m hm => by rw [hMain]; exact hnoHum r hr m hm⟩,
      sh, hrem, isAncestor_refl _ sh, by rw [hphiEq]; exact lexLe_refl _, fun hne => absurd rfl hne⟩

/-- Lifting `trunkMicroAct_step` to any finite list of `TrunkMicroAct ms` actions. -/
theorem trunkMicroAct_run {s : State} {ms : List MachineId} {acts : List Act}
    (hfc : FairClean s ms) (hacts : ∀ a ∈ acts, TrunkMicroAct ms a)
    {sh : CommitId} (hrem : s.remote.shared = some sh) :
    let s' := run {} s acts
    FairClean s' ms ∧ ∃ sh', s'.remote.shared = some sh' ∧
      isAncestor s'.dag sh sh' = true ∧ lexLe (fairPhi s' sh' ms) (fairPhi s sh ms) ∧
      (sh' ≠ sh → lexLt (fairPhi s' sh' ms) (fairPhi s sh ms)) := by
  induction acts generalizing s sh with
  | nil => exact ⟨hfc, sh, hrem, isAncestor_refl _ sh, lexLe_refl _, fun hne => absurd rfl hne⟩
  | cons a rest ih =>
    have ⟨hfc1, sh1, hrem1, hanc1, hle1, hne1⟩ := trunkMicroAct_step hfc (hacts a (List.Mem.head _)) hrem
    have ⟨hfc2, sh2, hrem2, hanc2, hle2, hne2⟩ := ih hfc1 (fun x hx => hacts x (List.Mem.tail _ hx)) hrem1
    have hp2 : DagPrefix (step {} s a).dag (run {} (step {} s a) rest).dag := run_dagPrefix {} _ rest
    have hanc12 : isAncestor (run {} (step {} s a) rest).dag sh sh2 = true :=
      isAncestor_trans hfc2.1.dagWf (by rwa [isAncestor_prefix hfc1.1.dagWf hp2 (hfc1.1.sharedLt sh1 hrem1)]) hanc2
    refine ⟨hfc2, sh2, hrem2, hanc12, lexLe_trans hle2 hle1, fun hne => ?_⟩
    by_cases h1 : sh1 = sh
    · subst h1; exact lexLt_of_lt_le (hne2 hne) hle1
    · exact lexLt_of_le_lt hle2 (hne1 h1)

theorem trunkMicroAct_run_notOn {s : State} {ms : List MachineId} {m : MachineId} {acts : List Act}
    (hacts : ∀ a ∈ acts, TrunkMicroAct ms a ∧ a.notOn m) :
    (run {} s acts).machines m = s.machines m := by
  induction acts generalizing s with
  | nil => rfl
  | cons a rest ih =>
    have h1 := hacts a (List.Mem.head _)
    rw [run, List.foldl_cons]
    change (run {} (step {} s a) rest).machines m = s.machines m
    rw [ih (fun x hx => hacts x (List.Mem.tail _ hx)), trunkMicroAct_notOn_other h1.1 h1.2]

end Multi
