import AigitFormal.Multi.TrunkMerge

namespace Multi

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
        ∀ x ∈ suffix, isAncestor s.dag oldSh x = true ∧ isAncestor s.dag x oldSh = false := by
    intro htm
    exact unshared_chain_descends ht.dagWf t hanc (fun c hct hco =>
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

theorem trunkInv_doSyncPush {s : State} (ht : TrunkInv s) (m : MachineId) (la : Bool) :
    TrunkInv (doSyncPush {} s m la) := by
  have hfb := doSyncPush_fullBasicInv ht.toFullBasicInv m la
  unfold doSyncPush at hfb ⊢; dsimp only at hfb ⊢
  cases h1 : (!(s.machines m).online || (s.machines m).forgotten) with
  | true => simp only [↓reduceIte]; exact ht
  | false =>
    simp only [h1, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
    cases h2 : (findRemoteSheet s.remote.sheets m == some .forgotten) with
    | true =>
      simp only [h2, ↓reduceIte] at hfb ⊢
      exact trunkInv_upd_meta ht hfb rfl rfl rfl
    | false =>
      simp only [h2, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      rcases ht.sharedSome with ⟨oldSh, holdSh⟩
      let pt? : Option CommitId :=
        match (s.machines m).sync.pendingMerge with
        | some mc => some mc
        | none => match (s.machines m).sync.lastShared with
          | none => some (s.machines m).main
          | some sh => if isAncestor s.dag sh (s.machines m).main && (s.machines m).main != sh
                       then some (s.machines m).main else none
      have hptShape : ∀ t, pt? = some t → t = (s.machines m).main ∨ (s.machines m).sync.pendingMerge = some t := by
        intro t ht0; dsimp only [pt?] at ht0
        cases hpm : (s.machines m).sync.pendingMerge with
        | some mc => rw [hpm] at ht0; injection ht0 with heq; subst heq; exact Or.inr rfl
        | none =>
          rw [hpm] at ht0
          cases hls : (s.machines m).sync.lastShared with
          | none => rw [hls] at ht0; injection ht0 with heq; subst heq; exact Or.inl rfl
          | some sh =>
            rw [hls] at ht0; dsimp only at ht0
            split at ht0
            · injection ht0 with heq; subst heq; exact Or.inl rfl
            · cases ht0
      let pair := match pt? with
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
        cases hpt : pt? with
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
      change TrunkInv { s with
        remote := { shared := pair.1
                    sheets := upsertRemoteSheet s.remote.sheets m (.active (buildStatusSheet {} s.dag m (s.machines m)))
                    versionRefs := rebuildMachineVersionRefs s.dag m (s.machines m) s.remote.versionRefs }
        machines := updMachine s.machines m { s.machines m with
          sheetSeq := (buildStatusSheet {} s.dag m (s.machines m)).seq
          sync := { (s.machines m).sync with lastShared := pair.2, pendingMerge := none } } }
      have hlrSub : ∀ x c,
          isLocalReach { s with
            remote := { shared := pair.1
                        sheets := upsertRemoteSheet s.remote.sheets m (.active (buildStatusSheet {} s.dag m (s.machines m)))
                        versionRefs := rebuildMachineVersionRefs s.dag m (s.machines m) s.remote.versionRefs }
            machines := updMachine s.machines m { s.machines m with
              sheetSeq := (buildStatusSheet {} s.dag m (s.machines m)).seq
              sync := { (s.machines m).sync with lastShared := pair.2, pendingMerge := none } } } x c →
          isLocalReach s x c := fun x c h => by
        unfold isLocalReach at h ⊢; dsimp only at h
        by_cases hxm : x = m
        · subst hxm; rw [updMachine_same] at h
          rcases h with h1 | ⟨_, h2, _⟩
          · exact Or.inl h1
          · cases h2
        · rw [updMachine_other hxm] at h; exact h
      refine {
        toFullBasicInv := hfb
        sharedSome := ⟨newSh, hnewSh⟩
        noForged := ht.noForged
        lastSharedAnc := fun x sh remSh hrem hx => by
          dsimp only at hrem hx; rw [hnewSh] at hrem; injection hrem with heq; subst heq
          by_cases hxm : x = m
          · subst hxm; rw [updMachine_same] at hx; exact hlsNew sh hx
          · rw [updMachine_other hxm] at hx
            exact isAncestor_trans ht.dagWf (ht.lastSharedAnc x sh oldSh holdSh hx) holdNew
        landCreatorMain := fun c ch ver cr hl => by
          dsimp only; by_cases hcm : cr = m
          · subst hcm; rw [updMachine_same]; exact ht.landCreatorMain c ch ver cr hl
          · rw [updMachine_other hcm]; exact ht.landCreatorMain c ch ver cr hl
        unsharedLandOwner := fun x c ch ver cr remSh hrem hlr hl hf => by
          dsimp only at hrem; rw [hnewSh] at hrem; injection hrem with heq; subst heq
          have hfOld : isAncestor s.dag c oldSh = false := by
            cases h0 : isAncestor s.dag c oldSh
            · rfl
            · have := isAncestor_trans ht.dagWf h0 holdNew; rw [this] at hf; cases hf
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
                    rcases hlrNew with h1 | ⟨mc, hpm, h2⟩
                    · exact Or.inl (isAncestor_trans ht.dagWf hanc h1)
                    · exact Or.inr ⟨mc, hpm, isAncestor_trans ht.dagWf hanc h2⟩
                  have hcr1 := ht.unsharedLandOwner x c ch ver cr oldSh holdSh (hlrSub x c hlr) hl h0
                  have hcr2 := ht.unsharedLandOwner m c ch ver cr oldSh holdSh hlrM hl h0
                  exact hxm (hcr1.symm.trans hcr2)
                · rfl
            exact ht.sharedLandKnown x sh oldSh c ch ver cr holdSh hx (hlrSub x c hlr) hl hcOld
        unsharedMainSingleParent := fun x c remSh hrem hc1 hc2 => by
          dsimp only at hrem hc1; rw [hnewSh] at hrem; injection hrem with heq; subst heq
          have hc1' : isAncestor s.dag c (s.machines x).main = true := by
            by_cases hxm : x = m
            · subst hxm; rw [updMachine_same] at hc1; exact hc1
            · rw [updMachine_other hxm] at hc1; exact hc1
          have hc2' : isAncestor s.dag c oldSh = false := by
            cases h0 : isAncestor s.dag c oldSh
            · rfl
            · have := isAncestor_trans ht.dagWf h0 holdNew; rw [this] at hc2; cases hc2
          exact ht.unsharedMainSingleParent x c oldSh holdSh hc1' hc2'
        pendingMergeShape := fun x mc remSh hrem hpmc => by
          dsimp only at hrem hpmc ⊢; rw [hnewSh] at hrem; injection hrem with heq; subst heq
          by_cases hxm : x = m
          · subst hxm; rw [updMachine_same] at hpmc; cases hpmc
          · rw [updMachine_other hxm] at hpmc ⊢
            rcases ht.pendingMergeShape x mc oldSh holdSh hpmc with h1 | ⟨sh0, om, hps, h1, h2, h3⟩
            · exact Or.inl h1
            · exact Or.inr ⟨sh0, om, hps, isAncestor_trans ht.dagWf h1 holdNew, h2, h3⟩
        syncRevertInv := fun r t0 cr remSh hrem hr => by
          dsimp only at hrem; rw [hnewSh] at hrem; injection hrem with heq; subst heq
          have ⟨h1, h2, ⟨ch, ver, h3⟩, ⟨sh0, h4a, h4b⟩, h5, h6⟩ := ht.syncRevertInv r t0 cr oldSh holdSh hr
          dsimp only
          have hmainEq : (updMachine s.machines m { s.machines m with
            sheetSeq := (buildStatusSheet {} s.dag m (s.machines m)).seq
            sync := { (s.machines m).sync with lastShared := pair.2, pendingMerge := none } } cr).main =
            (s.machines cr).main := by
            by_cases hcm : cr = m
            · subst hcm; rw [updMachine_same]
            · rw [updMachine_other hcm]
          refine ⟨by rw [hmainEq]; exact h1, h2, ⟨ch, ver, h3⟩,
            ⟨sh0, isAncestor_trans ht.dagWf h4a holdNew, h4b⟩, ?_, ?_⟩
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
                    have := isAncestor_trans ht.dagWf h4a holdt0
                    rw [this] at h4b; cases h4b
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
            · subst hcm; rw [updMachine_same] at hpmc; cases hpmc
            · rw [updMachine_other hcm] at hpmc; exact h6 mc hpmc ht0mc
      }

theorem trunkInv_doSyncAdvanceLocal {s : State} (ht : TrunkInv s) (m : MachineId) :
    TrunkInv (doSyncAdvanceLocal {} s m) := by
  have hfb := step_fullBasicInv ht.toFullBasicInv (.syncAdvanceLocal m)
  unfold step at hfb
  unfold doSyncAdvanceLocal at hfb ⊢; dsimp only at hfb ⊢
  cases hfg : (s.machines m).forgotten with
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
          cases h0 : isAncestor s.dag (s.machines m).main sh
          · simp [h0] at hcond
          · rfl
        have hmainMon : ∀ x a, isAncestor s.dag a (s.machines x).main = true →
            isAncestor s.dag a (updMachine s.machines m (reconcileChangesOnMain {} s.dag m { s.machines m with main := sh }) x).main = true := by
          intro x a ha; by_cases hxm : x = m
          · subst hxm; rw [updMachine_same]; exact isAncestor_trans ht.dagWf ha hmainSh
          · rw [updMachine_other hxm]; exact ha
        refine {
          toFullBasicInv := hfb
          sharedSome := ht.sharedSome
          noForged := ht.noForged
          lastSharedAnc := fun x s0 remSh hrem hx => by
            dsimp only at hx; by_cases hxm : x = m
            · subst hxm; rw [updMachine_same] at hx; exact ht.lastSharedAnc x s0 remSh hrem hx
            · rw [updMachine_other hxm] at hx; exact ht.lastSharedAnc x s0 remSh hrem hx
          landCreatorMain := fun c ch ver cr hl => hmainMon cr c (ht.landCreatorMain c ch ver cr hl)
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
          pendingMergeShape := fun x mc remSh hrem hpmc => by
            dsimp only at hpmc ⊢
            have hpmcOld : (s.machines x).sync.pendingMerge = some mc := by
              by_cases hxm : x = m; · subst hxm; rw [updMachine_same] at hpmc; exact hpmc
              · rw [updMachine_other hxm] at hpmc; exact hpmc
            rcases ht.pendingMergeShape x mc remSh hrem hpmcOld with h1 | ⟨s0, om, hps, h1, h2, h3⟩
            · exact Or.inl (hmainMon x mc h1)
            · exact Or.inr ⟨s0, om, hps, h1, hmainMon x om h2, h3⟩
          syncRevertInv := fun r t cr remSh hrem hr => by
            have ⟨h1, h2, h3, h4, h5, h6⟩ := ht.syncRevertInv r t cr remSh hrem hr
            dsimp only
            refine ⟨hmainMon cr r h1, h2, h3, h4, h5, fun mc hpmc htmc => ?_⟩
            by_cases hcm : cr = m
            · subst hcm; rw [updMachine_same] at hpmc; exact h6 mc hpmc htmc
            · rw [updMachine_other hcm] at hpmc; exact h6 mc hpmc htmc
        }


end Multi
