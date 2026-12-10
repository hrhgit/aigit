import AigitFormal.Multi.TrunkMerge

/-!
# Multi-machine protocol: `TrunkInv` preservation for `doSyncPush` and `doSyncAdvanceLocal`

Proves `pushTarget_firstParentChain`, `trunkInv_doSyncPush`, and `trunkInv_doSyncAdvanceLocal`.
-/

namespace Multi

theorem inspectSelfSheet_trunk_eq (cfg : Cfg) (s : State) (m : MachineId) (ms : MachineState) :
    (inspectSelfSheet cfg s m ms).1.main = ms.main ∧
    (inspectSelfSheet cfg s m ms).1.sync = ms.sync ∧
    (inspectSelfSheet cfg s m ms).1.knownVersions = ms.knownVersions := by
  unfold inspectSelfSheet; dsimp only
  cases findRemoteSheet s.remote.sheets m with
  | none => exact ⟨rfl, rfl, rfl⟩
  | some rs =>
    cases rs with
    | forgotten _ => exact ⟨rfl, rfl, rfl⟩
    | active _ => dsimp only; split <;> exact ⟨rfl, rfl, rfl⟩

/-- Advancing `remote.shared` from `oldSh` to `t` via `doSyncPush {} s m la` always extends
`firstParentChain s.dag oldSh`. -/
theorem pushTarget_firstParentChain {s : State} (ht : TrunkInv s) {m : MachineId}
    {oldSh t : CommitId} (hsh : s.remote.shared = some oldSh)
    (hpt : t = (s.machines m).main ∨ (s.machines m).sync.pendingMerge = some t)
    (hanc : isAncestor s.dag oldSh t = true) :
    (∀ c, isAncestor s.dag c t = true → isAncestor s.dag c oldSh = false →
      (isAncestor s.dag t (s.machines m).main = true ∧ isAncestor s.dag oldSh c = true) ∨
      ((s.machines m).sync.pendingMerge = some t ∧ firstParentChain s.dag t = firstParentChain s.dag oldSh ++ [t])) ∧
    ∃ suffix, firstParentChain s.dag t = firstParentChain s.dag oldSh ++ suffix ∧
      ∀ x ∈ suffix, isAncestor s.dag oldSh x = true ∧ isAncestor s.dag x oldSh = false := by
  have hcaseMain : isAncestor s.dag t (s.machines m).main = true →
      (∀ c, isAncestor s.dag c t = true → isAncestor s.dag c oldSh = false →
        isAncestor s.dag oldSh c = true) ∧
      ∃ suffix, firstParentChain s.dag t = firstParentChain s.dag oldSh ++ suffix ∧
        ∀ x ∈ suffix, isAncestor s.dag oldSh x = true ∧ isAncestor s.dag x oldSh = false := fun htm =>
    unshared_chain_descends ht.dagWf t hanc (fun c hct hco =>
      ht.unsharedMainSingleParent m c oldSh hsh (isAncestor_trans ht.dagWf hct htm) hco)
  rcases hpt with rfl | hpm
  · have ⟨h1, h2⟩ := hcaseMain (isAncestor_refl s.dag _)
    exact ⟨fun c hc1 hc2 => Or.inl ⟨isAncestor_refl s.dag _, h1 c hc1 hc2⟩, h2⟩
  · rcases ht.pendingMergeShape m t oldSh hsh hpm with htm | ⟨sh0, om, hps, hsh0, hom, hdiv⟩
    · have ⟨h1, h2⟩ := hcaseMain htm
      exact ⟨fun c hc1 hc2 => Or.inl ⟨htm, h1 c hc1 hc2⟩, h2⟩
    · by_cases heq : t = oldSh
      · subst heq
        exact ⟨fun c hc1 hc2 => (by rw [hc1] at hc2; cases hc2), [], by simp, fun _ h => by cases h⟩
      · have holdAnc : isAncestor s.dag oldSh sh0 = true := by
          rcases isAncestor_cases ht.dagWf hanc with h1 | ⟨p, hp, hqp⟩
          · exact absurd h1.symm heq
          · rw [hps] at hp; simp only [List.mem_cons, List.not_mem_nil, or_false] at hp
            rcases hp with rfl | rfl
            · exact hqp
            · exfalso
              have := isAncestor_trans ht.dagWf hsh0 hqp
              rw [this] at hdiv; cases hdiv
        have hshEq : sh0 = oldSh := isAncestor_antisymm ht.dagWf hsh0 holdAnc
        subst hshEq
        have hfp : firstParent s.dag t = some sh0 := by unfold firstParent; rw [hps]; rfl
        have hchain : firstParentChain s.dag t = firstParentChain s.dag sh0 ++ [t] :=
          firstParentChain_step ht.dagWf hfp
        have hnotanc : isAncestor s.dag t sh0 = false := by
          cases h0 : isAncestor s.dag t sh0
          · rfl
          · exact absurd (isAncestor_antisymm ht.dagWf h0 hanc) heq
        refine ⟨fun _ _ _ => Or.inr ⟨hpm, hchain⟩, [t], hchain, fun x hx => ?_⟩
        simp only [List.mem_singleton] at hx; subst hx; exact ⟨hanc, hnotanc⟩

private theorem trunkInv_push_core {s : State} (ht : TrunkInv s) {m : MachineId}
    {oldSh newSh : CommitId} {rem' : RemoteState} {ms' : MachineState}
    (holdSh : s.remote.shared = some oldSh)
    (hnewSh : rem'.shared = some newSh)
    (holdNew : isAncestor s.dag oldSh newSh = true)
    (hnewCase : newSh = oldSh ∨ (isLocalReach s m newSh ∧
      (newSh = (s.machines m).main ∨ (s.machines m).sync.pendingMerge = some newSh)))
    (hlsNew : ∀ sh, ms'.sync.lastShared = some sh → isAncestor s.dag sh newSh = true)
    (hlsDisj : ∀ sh, ms'.sync.lastShared = some sh →
      sh = newSh ∨ (newSh = oldSh ∧ (s.machines m).sync.lastShared = some sh))
    (hmain : ms'.main = (s.machines m).main)
    (hpm : ms'.sync.pendingMerge = none)
    (hkv : ms'.knownVersions = (s.machines m).knownVersions)
    (hfb : FullBasicInv {} { s with remote := rem', machines := updMachine s.machines m ms' }) :
    TrunkInv { s with remote := rem', machines := updMachine s.machines m ms' } := by
  have hlrSub : ∀ x c,
      isLocalReach { s with remote := rem', machines := updMachine s.machines m ms' } x c →
      isLocalReach s x c := fun x c h => by
    unfold isLocalReach at h ⊢; dsimp only at h
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same, hmain, hpm] at h
      rcases h with h1 | ⟨_, h2, _⟩; exact Or.inl h1; cases h2
    · rw [updMachine_other hxm] at h; exact h
  have hmainAll : ∀ x, (updMachine s.machines m ms' x).main = (s.machines x).main := fun x => by
    by_cases hxm : x = m; · subst hxm; rw [updMachine_same]; exact hmain
    · rw [updMachine_other hxm]
  refine {
    toFullBasicInv := hfb
    sharedSome := ⟨newSh, hnewSh⟩
    zeroAnc := ht.zeroAnc
    noForged := ht.noForged
    lastSharedAnc := fun x sh remSh hrem hx => by
      dsimp only at hrem hx; rw [hnewSh] at hrem; injection hrem with heq; subst heq
      by_cases hxm : x = m
      · subst hxm; rw [updMachine_same] at hx; exact hlsNew sh hx
      · rw [updMachine_other hxm] at hx
        exact isAncestor_trans ht.dagWf (ht.lastSharedAnc x sh oldSh holdSh hx) holdNew
    landCreatorMain := fun c ch ver cr hl => by
      dsimp only; rw [hmainAll cr]; exact ht.landCreatorMain c ch ver cr hl
    landCreatorKnown := fun c ch ver cr hl => by
      dsimp only; by_cases hcm : cr = m
      · subst hcm; rw [updMachine_same, hkv]; exact ht.landCreatorKnown c ch ver cr hl
      · rw [updMachine_other hcm]; exact ht.landCreatorKnown c ch ver cr hl
    unsharedLandOwner := fun x c ch ver cr remSh hrem hlr hl hf => by
      dsimp only at hrem; rw [hnewSh] at hrem; injection hrem with heq; subst heq
      have hfOld : isAncestor s.dag c oldSh = false := by
        cases h0 : isAncestor s.dag c oldSh; rfl
        have := isAncestor_trans ht.dagWf h0 holdNew; rw [this] at hf; cases hf
      exact ht.unsharedLandOwner x c ch ver cr oldSh holdSh (hlrSub x c hlr) hl hfOld
    sharedLandKnown := fun x sh remSh c ch ver cr hrem hx hlr hl hanc => by
      dsimp only at hrem hx; rw [hnewSh] at hrem; injection hrem with heq; subst heq
      by_cases hxm : x = m
      · subst hxm; rw [updMachine_same] at hx
        rcases hlsDisj sh hx with rfl | ⟨hEqSh, hxOld⟩
        · exact hanc
        · rw [hEqSh] at hanc
          exact ht.sharedLandKnown x sh oldSh c ch ver cr holdSh hxOld (hlrSub x c hlr) hl hanc
      · rw [updMachine_other hxm] at hx
        have hcOld : isAncestor s.dag c oldSh = true := by
          rcases hnewCase with rfl | ⟨hlrNew, _⟩
          · exact hanc
          · cases h0 : isAncestor s.dag c oldSh
            · exfalso
              have hlrM : isLocalReach s m c := by
                rcases hlrNew with h1 | ⟨mc, hpm0, h2⟩
                · exact Or.inl (isAncestor_trans ht.dagWf hanc h1)
                · exact Or.inr ⟨mc, hpm0, isAncestor_trans ht.dagWf hanc h2⟩
              have hcr1 := ht.unsharedLandOwner x c ch ver cr oldSh holdSh (hlrSub x c hlr) hl h0
              have hcr2 := ht.unsharedLandOwner m c ch ver cr oldSh holdSh hlrM hl h0
              exact hxm (hcr1.symm.trans hcr2)
            · rfl
        exact ht.sharedLandKnown x sh oldSh c ch ver cr holdSh hx (hlrSub x c hlr) hl hcOld
    unsharedMainSingleParent := fun x c remSh hrem hc1 hc2 => by
      dsimp only at hrem hc1; rw [hnewSh] at hrem; injection hrem with heq; subst heq
      rw [hmainAll x] at hc1
      have hc2' : isAncestor s.dag c oldSh = false := by
        cases h0 : isAncestor s.dag c oldSh; rfl
        have := isAncestor_trans ht.dagWf h0 holdNew; rw [this] at hc2; cases hc2
      exact ht.unsharedMainSingleParent x c oldSh holdSh hc1 hc2'
    mainAboveLastSharedSingleParent := fun x sh c hx hc1 hc2 => by
      dsimp only at hx hc1; rw [hmainAll x] at hc1
      by_cases hxm : x = m
      · subst hxm; rw [updMachine_same] at hx
        rcases hlsDisj sh hx with rfl | ⟨_, hxOld⟩
        · have hc2' : isAncestor s.dag c oldSh = false := by
            cases h0 : isAncestor s.dag c oldSh; rfl
            have := isAncestor_trans ht.dagWf h0 holdNew; rw [this] at hc2; cases hc2
          exact ht.unsharedMainSingleParent x c oldSh holdSh hc1 hc2'
        · exact ht.mainAboveLastSharedSingleParent x sh c hxOld hc1 hc2
      · rw [updMachine_other hxm] at hx
        exact ht.mainAboveLastSharedSingleParent x sh c hx hc1 hc2
    pendingMergeShape := fun x mc remSh hrem hpmc => by
      dsimp only at hrem hpmc ⊢; rw [hnewSh] at hrem; injection hrem with heq; subst heq
      rw [hmainAll x]
      by_cases hxm : x = m
      · subst hxm; rw [updMachine_same, hpm] at hpmc; cases hpmc
      · rw [updMachine_other hxm] at hpmc
        rcases ht.pendingMergeShape x mc oldSh holdSh hpmc with h1 | ⟨sh0, om, hps, h1, h2, h3⟩
        · exact Or.inl h1
        · exact Or.inr ⟨sh0, om, hps, isAncestor_trans ht.dagWf h1 holdNew, h2, h3⟩
    syncRevertInv := fun r ts cr remSh hrem hr => by
      dsimp only at hrem; rw [hnewSh] at hrem; injection hrem with heq; subst heq
      have ⟨h1, hall⟩ := ht.syncRevertInv r ts cr oldSh holdSh hr
      dsimp only; rw [hmainAll cr]
      refine ⟨h1, fun t0 ht0 => ?_⟩
      have ⟨h2, ⟨ch, ver, h3⟩, ⟨sh0, h4a, h4b⟩, h5, h6⟩ := hall t0 ht0
      refine ⟨h2, ⟨ch, ver, h3⟩, ⟨sh0, isAncestor_trans ht.dagWf h4a holdNew, h4b⟩, ?_, ?_⟩
      · intro x hx ht0x
        rcases hnewCase with rfl | ⟨hlrNew, hptNew⟩
        · exact h5 x hx ht0x
        · have ⟨hdesc, suf, hchain, hsuf⟩ := pushTarget_firstParentChain ht holdSh hptNew holdNew
          rw [hchain, List.mem_append] at hx
          rcases hx with hpre | hinSuf
          · exact h5 x hpre ht0x
          · have hxNew := firstParentChain_mem_isAncestor ht.dagWf (by rw [hchain, List.mem_append]; exact Or.inr hinSuf)
            have ht0New := isAncestor_trans ht.dagWf ht0x hxNew
            cases h0 : isAncestor s.dag t0 oldSh with
            | true =>
              have hrOld := h5 oldSh (firstParentChain_self_mem s.dag oldSh) h0
              exact isAncestor_trans ht.dagWf hrOld (hsuf x hinSuf).1
            | false =>
              rcases hdesc t0 ht0New h0 with ⟨_, holdt0⟩ | ⟨hpmNew, hchain1⟩
              · exfalso
                have := isAncestor_trans ht.dagWf h4a holdt0; rw [this] at h4b; cases h4b
              · have hxsing : x = newSh := by
                  rw [hchain1] at hchain
                  have hsufEq : suf = [newSh] := List.append_cancel_left hchain.symm
                  rw [hsufEq, List.mem_singleton] at hinSuf; exact hinSuf
                subst hxsing
                by_cases hcm : cr = m
                · subst hcm; exact h6 x hpmNew ht0x
                · exfalso
                  have hlrM : isLocalReach s m t0 := Or.inr ⟨x, hpmNew, ht0x⟩
                  exact hcm (ht.unsharedLandOwner m t0 ch ver cr oldSh holdSh hlrM h3 h0)
      · intro mc hpmc ht0mc
        by_cases hcm : cr = m
        · subst hcm; rw [updMachine_same, hpm] at hpmc; cases hpmc
        · rw [updMachine_other hcm] at hpmc; exact h6 mc hpmc ht0mc
  }

theorem trunkInv_doSyncPush {s : State} (ht : TrunkInv s) (m : MachineId) (la : Bool) :
    TrunkInv (doSyncPush {} s m la) := by
  have hfb := doSyncPush_fullBasicInv ht.toFullBasicInv m la
  unfold doSyncPush at hfb ⊢; dsimp only at hfb ⊢
  cases h1 : (!(s.machines m).online || (s.machines m).forgotten || (s.machines m).dupMachine) with
  | true => simp only [↓reduceIte]; exact ht
  | false =>
    simp only [h1, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
    have hin := inspectSelfSheet_trunk_eq {} s m (s.machines m)
    cases hok : !(inspectSelfSheet {} s m (s.machines m)).2 with
    | true =>
      simp only [hok, ↓reduceIte] at hfb ⊢
      exact trunkInv_upd_meta ht hfb hin.1 (congrArg SyncTmp.lastShared hin.2.1)
        (congrArg SyncTmp.pendingMerge hin.2.1) (fun _ h => hin.2.2 ▸ h)
    | false =>
      simp only [hok, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      rcases ht.sharedSome with ⟨oldSh, holdSh⟩
      have hptShape : ∀ t, pushTargetOf s m = some t →
          t = (s.machines m).main ∨ (s.machines m).sync.pendingMerge = some t := by
        intro t ht0; unfold pushTargetOf at ht0; dsimp only at ht0
        cases hpm : (s.machines m).sync.pendingMerge with
        | some mc => rw [hpm] at ht0; injection ht0 with heq; subst heq; exact Or.inr rfl
        | none =>
          rw [hpm] at ht0
          cases hls : (s.machines m).sync.lastShared with
          | none => rw [hls] at ht0; injection ht0 with heq; subst heq; exact Or.inl rfl
          | some sh =>
            rw [hls] at ht0; dsimp only at ht0
            split at ht0; · injection ht0 with heq; subst heq; exact Or.inl rfl
            · cases ht0
      let pair := match pushTargetOf s m with
        | none => (s.remote.shared, (s.machines m).sync.lastShared)
        | some t =>
          if (match s.remote.shared with | none => true | some cur => isAncestor s.dag cur t) then
            (some t, if la then none else some t)
          else (s.remote.shared, (s.machines m).sync.lastShared)
      have hpairProp : ∃ newSh, pair.1 = some newSh ∧ isAncestor s.dag oldSh newSh = true ∧
          (newSh = oldSh ∨ (isLocalReach s m newSh ∧
            (newSh = (s.machines m).main ∨ (s.machines m).sync.pendingMerge = some newSh))) ∧
          (∀ sh, pair.2 = some sh → isAncestor s.dag sh newSh = true) ∧
          (∀ sh, pair.2 = some sh → sh = newSh ∨ (newSh = oldSh ∧ (s.machines m).sync.lastShared = some sh)) := by
        dsimp only [pair]
        cases hpt : pushTargetOf s m with
        | none =>
          exact ⟨oldSh, holdSh, isAncestor_refl s.dag oldSh, Or.inl rfl,
            fun sh h => ht.lastSharedAnc m sh oldSh holdSh h, fun sh h => Or.inr ⟨rfl, h⟩⟩
        | some t =>
          dsimp only; rw [holdSh]; dsimp only
          by_cases hanc : isAncestor s.dag oldSh t = true
          · simp only [hanc, ↓reduceIte]
            have hshT := hptShape t hpt
            have hlrT : isLocalReach s m t := by
              rcases hshT with rfl | hpm
              · exact Or.inl (isAncestor_refl s.dag _)
              · exact Or.inr ⟨t, hpm, isAncestor_refl s.dag _⟩
            refine ⟨t, rfl, hanc, Or.inr ⟨hlrT, hshT⟩, ?_, ?_⟩
            · intro sh h; cases la
              · simp at h; subst h; exact isAncestor_refl s.dag t
              · simp at h
            · intro sh h; cases la
              · simp at h; exact Or.inl h.symm
              · simp at h
          · simp only [hanc, Bool.false_eq_true, ↓reduceIte]
            exact ⟨oldSh, rfl, isAncestor_refl s.dag oldSh, Or.inl rfl,
              fun sh h => ht.lastSharedAnc m sh oldSh holdSh h, fun sh h => Or.inr ⟨rfl, h⟩⟩
      rcases hpairProp with ⟨newSh, hnewSh, holdNew, hnewCase, hlsNew, hlsDisj⟩
      cases hcas : (false || (findRemoteSheet s.remote.sheets m == (s.machines m).selfSheetSeen)) with
      | true =>
        simp only [hcas, ↓reduceIte] at hfb ⊢
        exact trunkInv_push_core ht holdSh hnewSh holdNew hnewCase hlsNew hlsDisj hin.1 rfl hin.2.2 hfb
      | false =>
        simp only [hcas, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
        exact trunkInv_push_core ht holdSh hnewSh holdNew hnewCase hlsNew hlsDisj hin.1 rfl hin.2.2 hfb

theorem trunkInv_doSyncAdvanceLocal {s : State} (ht : TrunkInv s) (m : MachineId) :
    TrunkInv (doSyncAdvanceLocal {} s m) := by
  have hfb := step_fullBasicInv ht.toFullBasicInv (.syncAdvanceLocal m)
  unfold step at hfb; unfold doSyncAdvanceLocal at hfb ⊢; dsimp only at hfb ⊢
  cases hfg : ((s.machines m).forgotten || (s.machines m).dupMachine) with
  | true => simp only [↓reduceIte]; exact ht
  | false =>
    simp only [hfg, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
    cases hls : (s.machines m).sync.lastShared with
    | none => exact ht
    | some sh =>
      simp only [hls, Bool.false_and, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      unfold kernelAdvanceShared at hfb ⊢; dsimp only at hfb ⊢
      cases hcond : ((s.machines m).main == sh || !isAncestor s.dag (s.machines m).main sh) with
      | true => simp only [↓reduceIte]; exact ht
      | false =>
        simp only [hcond, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
        have hmainSh : isAncestor s.dag (s.machines m).main sh = true := by
          cases h0 : isAncestor s.dag (s.machines m).main sh; simp [h0] at hcond; rfl
        have hmainMon : ∀ x a, isAncestor s.dag a (s.machines x).main = true →
            isAncestor s.dag a (updMachine s.machines m (reconcileChangesOnMain {} s.dag { s.machines m with main := sh }) x).main = true := by
          intro x a ha; by_cases hxm : x = m
          · subst hxm; rw [updMachine_same]; exact isAncestor_trans ht.dagWf ha hmainSh
          · rw [updMachine_other hxm]; exact ha
        refine {
          toFullBasicInv := hfb
          sharedSome := ht.sharedSome
          zeroAnc := ht.zeroAnc
          noForged := ht.noForged
          lastSharedAnc := fun x s0 remSh hrem hx => by
            dsimp only at hx; by_cases hxm : x = m
            · subst hxm; rw [updMachine_same] at hx; exact ht.lastSharedAnc x s0 remSh hrem hx
            · rw [updMachine_other hxm] at hx; exact ht.lastSharedAnc x s0 remSh hrem hx
          landCreatorMain := fun c ch ver cr hl => hmainMon cr c (ht.landCreatorMain c ch ver cr hl)
          landCreatorKnown := fun c ch ver cr hl => by
            dsimp only; by_cases hcm : cr = m
            · subst hcm; rw [updMachine_same]; exact ht.landCreatorKnown c ch ver cr hl
            · rw [updMachine_other hcm]; exact ht.landCreatorKnown c ch ver cr hl
          unsharedLandOwner := fun x c ch ver cr remSh hrem hlr hl hf => by
            apply ht.unsharedLandOwner x c ch ver cr remSh hrem _ hl hf
            unfold isLocalReach at hlr ⊢; dsimp only at hlr
            by_cases hxm : x = m
            · subst hxm; rw [updMachine_same] at hlr
              rcases hlr with h1 | ⟨mc, hpm, h2⟩
              · exfalso
                have hcrem := isAncestor_trans ht.dagWf h1 (ht.lastSharedAnc x sh remSh hrem hls)
                rw [hcrem] at hf; cases hf
              · exact Or.inr ⟨mc, hpm, h2⟩
            · rw [updMachine_other hxm] at hlr; exact hlr
          sharedLandKnown := fun x s0 remSh c ch ver cr hrem hx hlr hl hanc => by
            dsimp only at hx; by_cases hxm : x = m
            · subst hxm; rw [updMachine_same] at hx
              dsimp only [reconcileChangesOnMain] at hx
              rw [hls] at hx; injection hx with heq; subst heq
              unfold isLocalReach at hlr; dsimp only at hlr; rw [updMachine_same] at hlr
              rcases hlr with h1 | ⟨mc, hpm, h2⟩
              · exact h1
              · exact ht.sharedLandKnown x sh remSh c ch ver cr hrem hls (Or.inr ⟨mc, hpm, h2⟩) hl hanc
            · rw [updMachine_other hxm] at hx
              unfold isLocalReach at hlr; dsimp only at hlr; rw [updMachine_other hxm] at hlr
              exact ht.sharedLandKnown x s0 remSh c ch ver cr hrem hx hlr hl hanc
          unsharedMainSingleParent := fun x c remSh hrem hc1 hc2 => by
            dsimp only at hc1; by_cases hxm : x = m
            · subst hxm; rw [updMachine_same] at hc1
              exfalso
              have hcrem := isAncestor_trans ht.dagWf hc1 (ht.lastSharedAnc x sh remSh hrem hls)
              rw [hcrem] at hc2; cases hc2
            · rw [updMachine_other hxm] at hc1
              exact ht.unsharedMainSingleParent x c remSh hrem hc1 hc2
          mainAboveLastSharedSingleParent := fun x s0 c hx hc1 hc2 => by
            dsimp only at hx hc1; by_cases hxm : x = m
            · subst hxm; rw [updMachine_same] at hx hc1
              dsimp only [reconcileChangesOnMain] at hx hc1
              rw [hls] at hx; injection hx with heq; subst heq
              rw [hc1] at hc2; cases hc2
            · rw [updMachine_other hxm] at hx hc1
              exact ht.mainAboveLastSharedSingleParent x s0 c hx hc1 hc2
          pendingMergeShape := fun x mc remSh hrem hpmc => by
            dsimp only at hpmc ⊢
            have hpmcOld : (s.machines x).sync.pendingMerge = some mc := by
              by_cases hxm : x = m; · subst hxm; rw [updMachine_same] at hpmc; exact hpmc
              · rw [updMachine_other hxm] at hpmc; exact hpmc
            rcases ht.pendingMergeShape x mc remSh hrem hpmcOld with h1 | ⟨s0, om, hps, h1, h2, h3⟩
            · exact Or.inl (hmainMon x mc h1)
            · exact Or.inr ⟨s0, om, hps, h1, hmainMon x om h2, h3⟩
          syncRevertInv := fun r ts cr remSh hrem hr => by
            have ⟨h1, hall⟩ := ht.syncRevertInv r ts cr remSh hrem hr
            dsimp only
            refine ⟨hmainMon cr r h1, fun t htMem => ?_⟩
            have ⟨h2, h3, h4, h5, h6⟩ := hall t htMem
            refine ⟨h2, h3, h4, h5, fun mc hpmc htmc => ?_⟩
            by_cases hcm : cr = m
            · subst hcm; rw [updMachine_same] at hpmc; exact h6 mc hpmc htmc
            · rw [updMachine_other hcm] at hpmc; exact h6 mc hpmc htmc
        }

theorem trunkInv_doRemoteDirectCommit {s : State} (ht : TrunkInv s)
    (p : CommitId) (tag : Nat) (edits : List (FileId × Val)) :
    TrunkInv (doRemoteDirectCommit s p tag edits none) := by
  have hfb := doRemoteDirectCommit_fullBasicInv ht.toFullBasicInv p tag edits none
  unfold doRemoteDirectCommit at hfb ⊢; dsimp only at hfb ⊢
  cases hcond : remoteDirectOk s p none with
  | false => simp only [Bool.false_eq_true, ↓reduceIte]; exact ht
  | true =>
    simp only [hcond, ↓reduceIte] at hfb ⊢
    rcases ht.sharedSome with ⟨oldSh, holdSh⟩
    unfold remoteDirectOk at hcond; dsimp only at hcond
    rw [Bool.and_eq_true, Bool.and_eq_true, holdSh] at hcond
    have hpEq : p = oldSh := beq_iff_eq.mp hcond.1.2
    subst hpEq
    let node : CommitNode := { parents := [p], kind := .git 999 tag none, tree := applyEdits (treeOf s.dag p) edits }
    let d' := (internCommit s.dag node).1
    let cid := (internCommit s.dag node).2
    have hp : DagPrefix s.dag d' := internCommit_prefix s.dag node
    have hwf' : DagWf d' := hfb.dagWf
    have hcidNode : d'[cid]? = some node := internCommit_node s.dag node
    have hcidPars : parentsOf d' cid = [p] := by unfold parentsOf; rw [hcidNode]
    have hfpCid : firstParent d' cid = some p := by unfold firstParent; rw [hcidPars]; rfl
    have hpAncCid : isAncestor d' p cid = true :=
      isAncestor_parent hwf' (by rw [hcidPars]; exact List.Mem.head _)
    have hnewNode : ∀ c n, d'[c]? = some n → (c < s.dag.length ∧ s.dag[c]? = some n) ∨ (c = cid ∧ n = node) := by
      intro c n hc
      by_cases hlt : c < s.dag.length
      · rw [hp.2 c hlt] at hc; exact Or.inl ⟨hlt, hc⟩
      · dsimp only [d'] at hc; unfold internCommit at hc
        cases hf : s.dag.findIdx? (· == node) with
        | some _ => rw [hf] at hc; exact absurd (List.getElem?_eq_some_iff.mp hc).1 hlt
        | none =>
          rw [hf] at hc; dsimp only at hc
          have hcidEq : cid = s.dag.length := by dsimp only [cid]; unfold internCommit; rw [hf]
          rw [List.getElem?_append_right (Nat.le_of_not_lt hlt)] at hc
          cases hd : c - s.dag.length with
          | zero =>
            rw [hd] at hc; simp at hc
            have hceq := Nat.le_antisymm (Nat.le_of_sub_eq_zero hd) (Nat.le_of_not_lt hlt)
            exact Or.inr ⟨hceq.trans hcidEq.symm, hc.symm⟩
          | succ _ => rw [hd] at hc; simp at hc
    have hlandOld : ∀ c ch ver cr, isLandKind d' c ch ver cr → c ≠ cid ∧ isLandKind s.dag c ch ver cr := by
      intro c ch ver cr ⟨n, hn, hk⟩
      have hnotCid : c ≠ cid := by
        intro heq; subst heq; rw [hcidNode] at hn; injection hn with h1; subst h1; cases hk
      rcases hnewNode c n hn with ⟨_, hold⟩ | ⟨hcc, _⟩
      · exact ⟨hnotCid, n, hold, hk⟩
      · exact absurd hcc hnotCid
    have hancCid : ∀ c, c ≠ cid → isAncestor d' c cid = true → isAncestor s.dag c p = true := by
      intro c hne hc
      rcases isAncestor_cases hwf' hc with rfl | ⟨q, hq, hcq⟩
      · exact absurd rfl hne
      · rw [hcidPars, List.mem_singleton] at hq; rw [hq] at hcq
        rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt p holdSh)] at hcq; exact hcq
    have hlrOld : ∀ x c, isLocalReach { s with dag := d', remote := { s.remote with shared := some cid } } x c →
        isLocalReach s x c := fun x c h => by
      unfold isLocalReach at h ⊢; dsimp only at h
      rcases h with h1 | ⟨mc, hpm, h2⟩
      · rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)] at h1; exact Or.inl h1
      · rw [isAncestor_prefix ht.dagWf hp (ht.pendingMergeLt x mc hpm)] at h2; exact Or.inr ⟨mc, hpm, h2⟩
    refine {
      toFullBasicInv := hfb
      sharedSome := ⟨cid, rfl⟩
      zeroAnc := internCommit_zeroAnc ht.dagWf ht.zeroAnc (List.Mem.head _) (ht.sharedLt p holdSh) hwf'
      noForged := fun c n hn x tag' f => by
        rcases hnewNode c n hn with ⟨_, hold⟩ | ⟨_, rfl⟩
        · exact ht.noForged c n hold x tag' f
        · intro h; cases h
      lastSharedAnc := fun x s0 remSh hrem hx => by
        dsimp only at hrem hx; injection hrem with heq; subst heq
        have h1 : isAncestor d' s0 p = true := by
          rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt p holdSh)]
          exact ht.lastSharedAnc x s0 p holdSh hx
        exact isAncestor_trans hwf' h1 hpAncCid
      landCreatorMain := fun c ch ver cr hl => by
        have ⟨_, hlOld⟩ := hlandOld c ch ver cr hl
        dsimp only; rw [isAncestor_prefix ht.dagWf hp (ht.mainLt cr)]
        exact ht.landCreatorMain c ch ver cr hlOld
      landCreatorKnown := fun c ch ver cr hl => by
        have ⟨_, hlOld⟩ := hlandOld c ch ver cr hl
        exact ht.landCreatorKnown c ch ver cr hlOld
      unsharedLandOwner := fun x c ch ver cr remSh hrem hlr hl hf => by
        dsimp only at hrem; injection hrem with heq; subst heq
        have ⟨_, hlOld⟩ := hlandOld c ch ver cr hl
        have hfOld : isAncestor s.dag c p = false := by
          cases h0 : isAncestor s.dag c p; rfl
          have h1 : isAncestor d' c p = true := by rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt p holdSh)]; exact h0
          have := isAncestor_trans hwf' h1 hpAncCid; rw [this] at hf; cases hf
        exact ht.unsharedLandOwner x c ch ver cr p holdSh (hlrOld x c hlr) hlOld hfOld
      sharedLandKnown := fun x s0 remSh c ch ver cr hrem hx hlr hl hanc => by
        dsimp only at hrem hx; injection hrem with heq; subst heq
        have ⟨hnotCid, hlOld⟩ := hlandOld c ch ver cr hl
        rw [isAncestor_prefix ht.dagWf hp (ht.lastSharedLt x s0 hx)]
        exact ht.sharedLandKnown x s0 p c ch ver cr holdSh hx (hlrOld x c hlr) hlOld (hancCid c hnotCid hanc)
      unsharedMainSingleParent := fun x c remSh hrem hc1 hc2 => by
        dsimp only at hrem hc1; injection hrem with heq; subst heq
        rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)] at hc1
        have hcLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hc1) (ht.mainLt x)
        have hc2' : isAncestor s.dag c p = false := by
          cases h0 : isAncestor s.dag c p; rfl
          have h1 : isAncestor d' c p = true := by rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt p holdSh)]; exact h0
          have := isAncestor_trans hwf' h1 hpAncCid; rw [this] at hc2; cases hc2
        rw [parentsOf_prefix hp hcLt]; exact ht.unsharedMainSingleParent x c p holdSh hc1 hc2'
      mainAboveLastSharedSingleParent := fun x s0 c hx hc1 hc2 => by
        dsimp only at hx hc1
        rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)] at hc1
        rw [isAncestor_prefix ht.dagWf hp (ht.lastSharedLt x s0 hx)] at hc2
        have hcLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hc1) (ht.mainLt x)
        rw [parentsOf_prefix hp hcLt]; exact ht.mainAboveLastSharedSingleParent x s0 c hx hc1 hc2
      pendingMergeShape := fun x mc remSh hrem hpmc => by
        dsimp only at hrem hpmc ⊢; injection hrem with heq; subst heq
        have hmcLt := ht.pendingMergeLt x mc hpmc
        rcases ht.pendingMergeShape x mc p holdSh hpmc with h1 | ⟨s0, om, hps, h1, h2, h3⟩
        · rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)]; exact Or.inl h1
        · right
          have homLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf h2) (ht.mainLt x)
          refine ⟨s0, om, by rw [parentsOf_prefix hp hmcLt]; exact hps,
            isAncestor_trans hwf' (by rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt p holdSh)]; exact h1) hpAncCid,
            by rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)]; exact h2,
            by rw [isAncestor_prefix ht.dagWf hp homLt]; exact h3⟩
      syncRevertInv := fun r ts cr remSh hrem hr => by
        dsimp only at hrem; injection hrem with heq; subst heq
        have hrOld : r < s.dag.length ∧ commitSyncRevertTargets s.dag r = some (ts, cr) := by
          unfold commitSyncRevertTargets at hr
          cases hget : d'[r]? with
          | none => rw [hget] at hr; cases hr
          | some n =>
            rw [hget] at hr
            rcases hnewNode r n hget with ⟨hlt, hold⟩ | ⟨_, rfl⟩
            · exact ⟨hlt, by unfold commitSyncRevertTargets; rw [hold]; exact hr⟩
            · dsimp only at hr; cases hr
        have ⟨h1, hall⟩ := ht.syncRevertInv r ts cr p holdSh hrOld.2
        refine ⟨by rw [isAncestor_prefix ht.dagWf hp (ht.mainLt cr)]; exact h1, fun t htMem => ?_⟩
        have ⟨h2, ⟨ch, ver, h3⟩, ⟨sh0, h4a, h4b⟩, h5, h6⟩ := hall t htMem
        have htLt := isLandKind_lt h3
        have htNotCid : t ≠ cid := by
          intro heq; subst heq; rcases h3 with ⟨n, hn, hk⟩
          have hget : d'[cid]? = some n := by rw [hp.2 cid htLt]; exact hn
          rw [hcidNode] at hget; injection hget with h1; subst h1; cases hk
        refine ⟨by rw [isAncestor_prefix ht.dagWf hp hrOld.1]; exact h2,
          ⟨ch, ver, (isLandKind_prefix hp htLt).mpr h3⟩,
          ⟨sh0, isAncestor_trans hwf' (by rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt p holdSh)]; exact h4a) hpAncCid,
                by rw [isAncestor_prefix ht.dagWf hp htLt]; exact h4b⟩, ?_, ?_⟩
        · intro x hx htx
          rw [firstParentChain_step hwf' hfpCid,
              firstParentChain_prefix ht.dagWf hp (ht.sharedLt p holdSh),
              List.mem_append, List.mem_singleton] at hx
          rcases hx with hpre | rfl
          · have hxLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf (firstParentChain_mem_isAncestor ht.dagWf hpre))
              (ht.sharedLt p holdSh)
            rw [isAncestor_prefix ht.dagWf hp hxLt] at htx ⊢; exact h5 x hpre htx
          · have htp := hancCid t htNotCid htx
            have hrp := h5 p (firstParentChain_self_mem s.dag p) htp
            have hrp' : isAncestor d' r p = true := by
              rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt p holdSh)]; exact hrp
            exact isAncestor_trans hwf' hrp' hpAncCid
        · intro mc hpmc htmc
          have hmcLt := ht.pendingMergeLt cr mc hpmc
          rw [isAncestor_prefix ht.dagWf hp hmcLt] at htmc ⊢; exact h6 mc hpmc htmc
    }

end Multi
