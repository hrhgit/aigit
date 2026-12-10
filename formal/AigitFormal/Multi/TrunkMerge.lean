import AigitFormal.Multi.TrunkAdd

/-!
# Multi-machine protocol: `TrunkInv` preservation for sync steps and `reach_trunkInv`

Completes the preservation of `TrunkInv` across `doSyncComputeMerge`, `doSyncPush`,
`doSyncAdvanceLocal`, `doSyncPull`, `doKillSync`, `doRemoteDirectCommit`, and all remaining
`Act.isNormal` steps, yielding `step_trunkInv` and `reach_trunkInv`.
-/

namespace Multi

/-- Setting `m.sync.pendingMerge := some m.main` preserves `TrunkInv`. -/
private theorem trunkInv_set_pending_main {s : State} (ht : TrunkInv s) {m : MachineId}
    {ms' : MachineState}
    (hfb' : FullBasicInv {} { s with machines := updMachine s.machines m ms' })
    (hmain : ms'.main = (s.machines m).main)
    (hls : ms'.sync.lastShared = (s.machines m).sync.lastShared)
    (hpm : ms'.sync.pendingMerge = some (s.machines m).main) :
    TrunkInv { s with machines := updMachine s.machines m ms' } := by
  have hlr' : ∀ x c, isLocalReach { s with machines := updMachine s.machines m ms' } x c →
      isLocalReach s x c := fun x c h => by
    unfold isLocalReach at h ⊢; dsimp only at h
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same, hmain, hpm] at h
      rcases h with h1 | ⟨mc, h2, h3⟩
      · exact Or.inl h1
      · injection h2 with heq; subst heq; exact Or.inl h3
    · rw [updMachine_other hxm] at h; exact h
  refine {
    toFullBasicInv := hfb'
    sharedSome := ht.sharedSome
    noForged := ht.noForged
    lastSharedAnc := fun x s0 remSh hsh hx => by
      dsimp only at hx; by_cases hxm : x = m
      · subst hxm; rw [updMachine_same, hls] at hx; exact ht.lastSharedAnc x s0 remSh hsh hx
      · rw [updMachine_other hxm] at hx; exact ht.lastSharedAnc x s0 remSh hsh hx
    landCreatorMain := fun c ch ver cr hl => by
      dsimp only; by_cases hcm : cr = m
      · subst hcm; rw [updMachine_same, hmain]; exact ht.landCreatorMain c ch ver cr hl
      · rw [updMachine_other hcm]; exact ht.landCreatorMain c ch ver cr hl
    unsharedLandOwner := fun x c ch ver cr remSh hsh hlr hl hf =>
      ht.unsharedLandOwner x c ch ver cr remSh hsh (hlr' x c hlr) hl hf
    sharedLandKnown := fun x s0 remSh c ch ver cr hsh hx hlr hl ha => by
      dsimp only at hx; by_cases hxm : x = m
      · subst hxm; rw [updMachine_same, hls] at hx
        exact ht.sharedLandKnown x s0 remSh c ch ver cr hsh hx (hlr' x c hlr) hl ha
      · rw [updMachine_other hxm] at hx
        exact ht.sharedLandKnown x s0 remSh c ch ver cr hsh hx (hlr' x c hlr) hl ha
    unsharedMainSingleParent := fun x c remSh hsh hc1 hc2 => by
      dsimp only at hc1; by_cases hxm : x = m
      · subst hxm; rw [updMachine_same, hmain] at hc1; exact ht.unsharedMainSingleParent x c remSh hsh hc1 hc2
      · rw [updMachine_other hxm] at hc1; exact ht.unsharedMainSingleParent x c remSh hsh hc1 hc2
    pendingMergeShape := fun x mc remSh hsh hpmc => by
      dsimp only at hpmc ⊢; by_cases hxm : x = m
      · subst hxm; rw [updMachine_same, hpm] at hpmc; injection hpmc with heq; subst heq
        rw [updMachine_same, hmain]; exact Or.inl (isAncestor_refl s.dag _)
      · rw [updMachine_other hxm] at hpmc ⊢; exact ht.pendingMergeShape x mc remSh hsh hpmc
    syncRevertInv := fun r t cr remSh hsh hr => by
      have ⟨h1, h2, h3, h4, h5, h6⟩ := ht.syncRevertInv r t cr remSh hsh hr
      dsimp only; by_cases hcm : cr = m
      · subst hcm; rw [updMachine_same, hmain, hpm]
        exact ⟨h1, h2, h3, h4, h5, fun mc hpmc _ => by injection hpmc with heq; subst heq; exact h1⟩
      · rw [updMachine_other hcm]; exact ⟨h1, h2, h3, h4, h5, h6⟩
  }

/-- Appending a 2-parent merge commit `[sh, m.main]` to `s.dag` and setting `m.sync.pendingMerge`
preserves `TrunkInv`. -/
private theorem trunkInv_set_pending_merge {s : State} (ht : TrunkInv s) {m : MachineId}
    {sh : CommitId} {mergedTree : Tree} {ms' : MachineState}
    (hls : (s.machines m).sync.lastShared = some sh)
    (hdiv : isAncestor s.dag sh (s.machines m).main = false)
    (hfb' : FullBasicInv {} { s with dag := (internCommit s.dag { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }).1,
                                     machines := updMachine s.machines m ms' })
    (hmain : ms'.main = (s.machines m).main)
    (hls' : ms'.sync.lastShared = some sh)
    (hpm' : ms'.sync.pendingMerge = some (internCommit s.dag { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }).2) :
    TrunkInv { s with dag := (internCommit s.dag { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }).1,
                      machines := updMachine s.machines m ms' } := by
  let node : CommitNode := { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }
  let d' := (internCommit s.dag node).1
  let mc := (internCommit s.dag node).2
  have hp : DagPrefix s.dag d' := internCommit_prefix s.dag node
  have hwf' : DagWf d' := hfb'.dagWf
  have hmcNode : d'[mc]? = some node := internCommit_node s.dag node
  have hmcPars : parentsOf d' mc = [sh, (s.machines m).main] := by
    unfold parentsOf; rw [hmcNode]
  have hnewNode : ∀ c n, d'[c]? = some n → (c < s.dag.length ∧ s.dag[c]? = some n) ∨ (c = mc ∧ n = node) := by
    intro c n hc
    by_cases hlt : c < s.dag.length
    · rw [hp.2 c hlt] at hc; exact Or.inl ⟨hlt, hc⟩
    · dsimp only [d'] at hc; unfold internCommit at hc
      cases hf : s.dag.findIdx? (· == node) with
      | some idx => rw [hf] at hc; dsimp only at hc; exact absurd (List.getElem?_eq_some_iff.mp hc).1 hlt
      | none =>
        rw [hf] at hc; dsimp only at hc
        have hmcEq : mc = s.dag.length := by dsimp only [mc]; unfold internCommit; rw [hf]
        rw [List.getElem?_append_right (Nat.le_of_not_lt hlt)] at hc
        cases hd : c - s.dag.length with
        | zero =>
          rw [hd] at hc; simp at hc
          have hceq := Nat.le_antisymm (Nat.le_of_sub_eq_zero hd) (Nat.le_of_not_lt hlt)
          exact Or.inr ⟨hceq.trans hmcEq.symm, hc.symm⟩
        | succ _ => rw [hd] at hc; simp at hc
  have hshLt : sh < s.dag.length := ht.lastSharedLt m sh hls
  have hancMc : ∀ c, isAncestor d' c mc = true →
      c = mc ∨ isAncestor s.dag c sh = true ∨ isAncestor s.dag c (s.machines m).main = true := by
    intro c hc
    rcases isAncestor_cases hwf' hc with rfl | ⟨p, hp0, hcp⟩
    · exact Or.inl rfl
    · rw [hmcPars] at hp0
      simp only [List.mem_cons, List.not_mem_nil, or_false] at hp0
      rcases hp0 with rfl | rfl
      · rw [isAncestor_prefix ht.dagWf hp hshLt] at hcp; exact Or.inr (Or.inl hcp)
      · rw [isAncestor_prefix ht.dagWf hp (ht.mainLt m)] at hcp; exact Or.inr (Or.inr hcp)
  have hlandOld : ∀ c ch ver cr, isLandKind d' c ch ver cr → c ≠ mc ∧ isLandKind s.dag c ch ver cr := by
    intro c ch ver cr ⟨n, hn, hk⟩
    have hnotMc : c ≠ mc := by
      intro heq; subst heq; rw [hmcNode] at hn; injection hn with h1; subst h1; cases hk
    rcases hnewNode c n hn with ⟨_, hold⟩ | ⟨hcm, _⟩
    · exact ⟨hnotMc, n, hold, hk⟩
    · exact absurd hcm hnotMc
  have hlr' : ∀ x c, isLocalReach { s with dag := d', machines := updMachine s.machines m ms' } x c →
      (x = m ∧ (c = mc ∨ isAncestor s.dag c sh = true)) ∨ isLocalReach s x c := by
    intro x c h
    unfold isLocalReach at h; dsimp only at h
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same, hmain, hpm'] at h
      rcases h with h1 | ⟨mc0, hpmc, h2⟩
      · rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)] at h1; exact Or.inr (Or.inl h1)
      · injection hpmc with heq; subst heq
        rcases hancMc c h2 with rfl | hsh0 | hm0
        · exact Or.inl ⟨rfl, Or.inl rfl⟩
        · exact Or.inl ⟨rfl, Or.inr hsh0⟩
        · exact Or.inr (Or.inl hm0)
    · rw [updMachine_other hxm] at h
      rcases h with h1 | ⟨mc0, hpmc, h2⟩
      · rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)] at h1; exact Or.inr (Or.inl h1)
      · rw [isAncestor_prefix ht.dagWf hp (ht.pendingMergeLt x mc0 hpmc)] at h2; exact Or.inr (Or.inr ⟨mc0, hpmc, h2⟩)
  have hmainAll : ∀ x, (updMachine s.machines m ms' x).main = (s.machines x).main := fun x => by
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same]; exact hmain
    · rw [updMachine_other hxm]
  have hlsAll : ∀ x, (updMachine s.machines m ms' x).sync.lastShared = (s.machines x).sync.lastShared := fun x => by
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same, hls', hls]
    · rw [updMachine_other hxm]
  refine {
    toFullBasicInv := hfb'
    sharedSome := ht.sharedSome
    noForged := fun c n hn x tag f => by
      rcases hnewNode c n hn with ⟨_, hold⟩ | ⟨_, rfl⟩
      · exact ht.noForged c n hold x tag f
      · intro h; cases h
    lastSharedAnc := fun x s0 remSh hsh hx => by
      dsimp only at hx; rw [hlsAll x] at hx
      rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)]
      exact ht.lastSharedAnc x s0 remSh hsh hx
    landCreatorMain := fun c ch ver cr hl => by
      have ⟨_, hlOld⟩ := hlandOld c ch ver cr hl
      dsimp only; rw [hmainAll cr, isAncestor_prefix ht.dagWf hp (ht.mainLt cr)]
      exact ht.landCreatorMain c ch ver cr hlOld
    unsharedLandOwner := fun x c ch ver cr remSh hsh hlrx hl hnot => by
      have ⟨hnotMc, hlOld⟩ := hlandOld c ch ver cr hl
      rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hnot
      rcases hlr' x c hlrx with ⟨rfl, hcm | hcsh⟩ | hlrOld
      · exact absurd hcm hnotMc
      · exfalso
        have hcrem := isAncestor_trans ht.dagWf hcsh (ht.lastSharedAnc x sh remSh hsh hls)
        rw [hcrem] at hnot; cases hnot
      · exact ht.unsharedLandOwner x c ch ver cr remSh hsh hlrOld hlOld hnot
    sharedLandKnown := fun x s0 remSh c ch ver cr hsh hx hlrx hl hanc => by
      have ⟨hnotMc, hlOld⟩ := hlandOld c ch ver cr hl
      dsimp only at hx; rw [hlsAll x] at hx
      rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hanc
      rw [isAncestor_prefix ht.dagWf hp (ht.lastSharedLt x s0 hx)]
      rcases hlr' x c hlrx with ⟨rfl, hcm | hcsh⟩ | hlrOld
      · exact absurd hcm hnotMc
      · rw [hls] at hx; injection hx with heq; subst heq; exact hcsh
      · exact ht.sharedLandKnown x s0 remSh c ch ver cr hsh hx hlrOld hlOld hanc
    unsharedMainSingleParent := fun x c remSh hsh hc1 hc2 => by
      dsimp only at hc1; rw [hmainAll x, isAncestor_prefix ht.dagWf hp (ht.mainLt x)] at hc1
      rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hc2
      have hcLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hc1) (ht.mainLt x)
      rw [parentsOf_prefix hp hcLt]
      exact ht.unsharedMainSingleParent x c remSh hsh hc1 hc2
    pendingMergeShape := fun x mc0 remSh hsh hpmc => by
      dsimp only at hpmc ⊢; rw [hmainAll x]
      by_cases hxm : x = m
      · subst hxm; rw [updMachine_same, hpm'] at hpmc
        injection hpmc with heq; subst heq
        right
        refine ⟨sh, (s.machines x).main, hmcPars, ?_, isAncestor_refl d' _, ?_⟩
        · rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)]
          exact ht.lastSharedAnc x sh remSh hsh hls
        · rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)]; exact hdiv
      · rw [updMachine_other hxm] at hpmc
        have hmcLt := ht.pendingMergeLt x mc0 hpmc
        rcases ht.pendingMergeShape x mc0 remSh hsh hpmc with h1 | ⟨s0, om, hps, h1, h2, h3⟩
        · rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)]; exact Or.inl h1
        · right
          have homLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf h2) (ht.mainLt x)
          refine ⟨s0, om, by rw [parentsOf_prefix hp hmcLt]; exact hps,
            by rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)]; exact h1,
            by rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)]; exact h2,
            by rw [isAncestor_prefix ht.dagWf hp homLt]; exact h3⟩
    syncRevertInv := fun r t cr remSh hsh hr => by
      have hrOld : r < s.dag.length ∧ commitSyncRevertInfo s.dag r = some (t, cr) := by
        unfold commitSyncRevertInfo at hr
        cases hget : d'[r]? with
        | none => rw [hget] at hr; cases hr
        | some n =>
          rw [hget] at hr
          rcases hnewNode r n hget with ⟨hlt, hold⟩ | ⟨_, rfl⟩
          · exact ⟨hlt, by unfold commitSyncRevertInfo; rw [hold]; exact hr⟩
          · dsimp only at hr; cases hr
      have ⟨h1, h2, ⟨ch, ver, h3⟩, ⟨sh0, h4a, h4b⟩, h5, h6⟩ := ht.syncRevertInv r t cr remSh hsh hrOld.2
      have htLt := isLandKind_lt h3
      dsimp only
      refine ⟨by rw [hmainAll cr, isAncestor_prefix ht.dagWf hp (ht.mainLt cr)]; exact h1,
        by rw [isAncestor_prefix ht.dagWf hp hrOld.1]; exact h2,
        ⟨ch, ver, (isLandKind_prefix hp htLt).mpr h3⟩,
        ⟨sh0, by rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)]; exact h4a,
              by rw [isAncestor_prefix ht.dagWf hp htLt]; exact h4b⟩, ?_, ?_⟩
      · intro x hx htx
        rw [firstParentChain_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hx
        have hxLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf (firstParentChain_mem_isAncestor ht.dagWf hx))
          (ht.sharedLt remSh hsh)
        rw [isAncestor_prefix ht.dagWf hp hxLt] at htx ⊢
        exact h5 x hx htx
      · intro mc0 hpmc htmc
        by_cases hcm : cr = m
        · subst hcm; rw [updMachine_same, hpm'] at hpmc; injection hpmc with heq; subst heq
          have hrMain : isAncestor d' r (s.machines cr).main = true := by
            rw [isAncestor_prefix ht.dagWf hp (ht.mainLt cr)]; exact h1
          exact isAncestor_step hwf' (by rw [hmcPars]; simp) hrMain
        · rw [updMachine_other hcm] at hpmc
          have hmcLt := ht.pendingMergeLt cr mc0 hpmc
          rw [isAncestor_prefix ht.dagWf hp hmcLt] at htmc ⊢
          exact h6 mc0 hpmc htmc
  }

theorem trunkInv_doSyncComputeMerge {s : State} (ht : TrunkInv s) (m : MachineId) :
    TrunkInv (doSyncComputeMerge {} s m) := by
  have hfb := doSyncComputeMerge_fullBasicInv ht.toFullBasicInv m
  unfold doSyncComputeMerge at hfb ⊢; dsimp only at hfb ⊢
  cases hfg : (s.machines m).forgotten with
  | true => simp only [↓reduceIte]; exact ht
  | false =>
    simp only [hfg, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
    cases hls : (s.machines m).sync.lastShared with
    | none =>
      simp only [hls] at hfb ⊢
      exact trunkInv_set_pending_main ht hfb rfl hls.symm rfl
    | some sh =>
      simp only [hls] at hfb ⊢
      cases heq : ((s.machines m).main == sh) with
      | true =>
        simp only [heq, ↓reduceIte] at hfb ⊢
        exact trunkInv_clear_pending ht hfb rfl hls.symm rfl
      | false =>
        simp only [heq, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
        cases ha1 : isAncestor s.dag sh (s.machines m).main with
        | true =>
          simp only [ha1, ↓reduceIte] at hfb ⊢
          exact trunkInv_set_pending_main ht hfb rfl hls.symm rfl
        | false =>
          simp only [ha1, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
          cases ha2 : isAncestor s.dag (s.machines m).main sh with
          | true =>
            simp only [ha2, ↓reduceIte, Bool.false_and, Bool.false_eq_true] at hfb ⊢
            exact trunkInv_clear_pending ht hfb rfl hls.symm rfl
          | false =>
            simp only [ha2, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
            cases hm : merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
                (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
            | ok mergedTree =>
              simp only [hm] at hfb ⊢
              exact trunkInv_set_pending_merge ht hls ha1 hfb rfl rfl rfl
            | conflict cfiles =>
              simp only [hm] at hfb ⊢
              let locals := localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions
              cases hhit : (locals.filter fun c => listsIntersect (commitChangedFiles s.dag c) cfiles).getLast? with
              | some latestHit =>
                have hmem : latestHit ∈ locals := by
                  have h1 := List.mem_of_getLast? hhit
                  rw [List.mem_filter] at h1; exact h1.1
                exact trunkInv_revertWithBlockers ht hls ha1 (fun _ h => h) (locals.length + 1) latestHit hmem
              | none =>
                dsimp only [locals] at hhit
                rw [hhit] at hfb
                exact trunkInv_clear_pending ht hfb rfl hls.symm rfl


end Multi
