import AigitFormal.Multi.TrunkAdd

/-!
# Multi-machine protocol: `TrunkInv` preservation for `rollbackLostRace` and `doSyncComputeMerge`

Proves `trunkInv_rollbackLostRace` and `trunkInv_doSyncComputeMerge`.
-/

namespace Multi

/-- Setting `m.sync.pendingMerge := some m.main` preserves `TrunkInv`. -/
private theorem trunkInv_set_pending_main {s : State} (ht : TrunkInv s) {m : MachineId}
    {ms' : MachineState}
    (hfb' : FullBasicInv {} { s with machines := updMachine s.machines m ms' })
    (hmain : ms'.main = (s.machines m).main)
    (hls : ms'.sync.lastShared = (s.machines m).sync.lastShared)
    (hpm : ms'.sync.pendingMerge = some (s.machines m).main)
    (hkv : ∀ v, v ∈ (s.machines m).knownVersions → v ∈ ms'.knownVersions) :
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
    zeroAnc := ht.zeroAnc
    noForged := ht.noForged
    lastSharedAnc := fun x s0 remSh hsh hx => by
      dsimp only at hx; by_cases hxm : x = m
      · subst hxm; rw [updMachine_same, hls] at hx; exact ht.lastSharedAnc x s0 remSh hsh hx
      · rw [updMachine_other hxm] at hx; exact ht.lastSharedAnc x s0 remSh hsh hx
    landCreatorMain := fun c ch ver cr hl => by
      dsimp only; by_cases hcm : cr = m
      · subst hcm; rw [updMachine_same, hmain]; exact ht.landCreatorMain c ch ver cr hl
      · rw [updMachine_other hcm]; exact ht.landCreatorMain c ch ver cr hl
    landCreatorKnown := fun c ch ver cr hl => by
      dsimp only; by_cases hcm : cr = m
      · subst hcm; rw [updMachine_same]; exact hkv ver (ht.landCreatorKnown c ch ver cr hl)
      · rw [updMachine_other hcm]; exact ht.landCreatorKnown c ch ver cr hl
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
    mainAboveLastSharedSingleParent := fun x s0 c hx hc1 hc2 => by
      dsimp only at hx hc1; by_cases hxm : x = m
      · subst hxm; rw [updMachine_same, hls] at hx; rw [updMachine_same, hmain] at hc1
        exact ht.mainAboveLastSharedSingleParent x s0 c hx hc1 hc2
      · rw [updMachine_other hxm] at hx hc1; exact ht.mainAboveLastSharedSingleParent x s0 c hx hc1 hc2
    pendingMergeShape := fun x mc remSh hsh hpmc => by
      dsimp only at hpmc ⊢; by_cases hxm : x = m
      · subst hxm; rw [updMachine_same, hpm] at hpmc; injection hpmc with heq; subst heq
        rw [updMachine_same, hmain]; exact Or.inl (isAncestor_refl s.dag _)
      · rw [updMachine_other hxm] at hpmc ⊢; exact ht.pendingMergeShape x mc remSh hsh hpmc
    syncRevertInv := fun r ts cr remSh hsh hr => by
      have ⟨h1, hall⟩ := ht.syncRevertInv r ts cr remSh hsh hr
      dsimp only; by_cases hcm : cr = m
      · subst hcm; rw [updMachine_same, hmain, hpm]
        exact ⟨h1, fun t htMem => by
          have ⟨h2, h3, h4, h5, _⟩ := hall t htMem
          exact ⟨h2, h3, h4, h5, fun mc hpmc _ => by injection hpmc with heq; subst heq; exact h1⟩⟩
      · rw [updMachine_other hcm]; exact ⟨h1, hall⟩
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
    (hpm' : ms'.sync.pendingMerge = some (internCommit s.dag { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }).2)
    (hkv : ∀ v, v ∈ (s.machines m).knownVersions → v ∈ ms'.knownVersions) :
    TrunkInv { s with dag := (internCommit s.dag { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }).1,
                      machines := updMachine s.machines m ms' } := by
  let node : CommitNode := { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }
  let d' := (internCommit s.dag node).1
  let mc := (internCommit s.dag node).2
  have hp : DagPrefix s.dag d' := internCommit_prefix s.dag node
  have hwf' : DagWf d' := hfb'.dagWf
  have hmcNode : d'[mc]? = some node := internCommit_node s.dag node
  have hmcPars : parentsOf d' mc = [sh, (s.machines m).main] := by unfold parentsOf; rw [hmcNode]
  have hnewNode : ∀ c n, d'[c]? = some n → (c < s.dag.length ∧ s.dag[c]? = some n) ∨ (c = mc ∧ n = node) := by
    intro c n hc
    by_cases hlt : c < s.dag.length
    · rw [hp.2 c hlt] at hc; exact Or.inl ⟨hlt, hc⟩
    · dsimp only [d'] at hc; unfold internCommit at hc
      cases hf : s.dag.findIdx? (· == node) with
      | some _ => rw [hf] at hc; exact absurd (List.getElem?_eq_some_iff.mp hc).1 hlt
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
    intro x c h; unfold isLocalReach at h; dsimp only at h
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
    by_cases hxm : x = m; · subst hxm; rw [updMachine_same]; exact hmain
    · rw [updMachine_other hxm]
  have hlsAll : ∀ x, (updMachine s.machines m ms' x).sync.lastShared = (s.machines x).sync.lastShared := fun x => by
    by_cases hxm : x = m; · subst hxm; rw [updMachine_same, hls', hls]
    · rw [updMachine_other hxm]
  refine {
    toFullBasicInv := hfb'
    sharedSome := ht.sharedSome
    zeroAnc := internCommit_zeroAnc ht.dagWf ht.zeroAnc (List.Mem.head _) hshLt hwf'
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
    landCreatorKnown := fun c ch ver cr hl => by
      have ⟨_, hlOld⟩ := hlandOld c ch ver cr hl
      dsimp only; by_cases hcm : cr = m
      · subst hcm; rw [updMachine_same]; exact hkv ver (ht.landCreatorKnown c ch ver cr hlOld)
      · rw [updMachine_other hcm]; exact ht.landCreatorKnown c ch ver cr hlOld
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
      rw [parentsOf_prefix hp hcLt]; exact ht.unsharedMainSingleParent x c remSh hsh hc1 hc2
    mainAboveLastSharedSingleParent := fun x s0 c hx hc1 hc2 => by
      dsimp only at hx hc1; rw [hlsAll x] at hx
      rw [hmainAll x, isAncestor_prefix ht.dagWf hp (ht.mainLt x)] at hc1
      rw [isAncestor_prefix ht.dagWf hp (ht.lastSharedLt x s0 hx)] at hc2
      have hcLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hc1) (ht.mainLt x)
      rw [parentsOf_prefix hp hcLt]; exact ht.mainAboveLastSharedSingleParent x s0 c hx hc1 hc2
    pendingMergeShape := fun x mc0 remSh hsh hpmc => by
      dsimp only at hpmc ⊢; rw [hmainAll x]
      by_cases hxm : x = m
      · subst hxm; rw [updMachine_same, hpm'] at hpmc
        injection hpmc with heq; subst heq; right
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
    syncRevertInv := fun r ts cr remSh hsh hr => by
      have hrOld : r < s.dag.length ∧ commitSyncRevertTargets s.dag r = some (ts, cr) := by
        unfold commitSyncRevertTargets at hr
        cases hget : d'[r]? with
        | none => rw [hget] at hr; cases hr
        | some n =>
          rw [hget] at hr
          rcases hnewNode r n hget with ⟨hlt, hold⟩ | ⟨_, rfl⟩
          · exact ⟨hlt, by unfold commitSyncRevertTargets; rw [hold]; exact hr⟩
          · dsimp only at hr; cases hr
      have ⟨h1, hall⟩ := ht.syncRevertInv r ts cr remSh hsh hrOld.2
      dsimp only
      refine ⟨by rw [hmainAll cr, isAncestor_prefix ht.dagWf hp (ht.mainLt cr)]; exact h1, fun t htMem => ?_⟩
      have ⟨h2, ⟨ch, ver, h3⟩, ⟨sh0, h4a, h4b⟩, h5, h6⟩ := hall t htMem
      have htLt := isLandKind_lt h3
      refine ⟨by rw [isAncestor_prefix ht.dagWf hp hrOld.1]; exact h2,
        ⟨ch, ver, (isLandKind_prefix hp htLt).mpr h3⟩,
        ⟨sh0, by rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)]; exact h4a,
              by rw [isAncestor_prefix ht.dagWf hp htLt]; exact h4b⟩, ?_, ?_⟩
      · intro x hx htx
        rw [firstParentChain_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hx
        have hxLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf (firstParentChain_mem_isAncestor ht.dagWf hx))
          (ht.sharedLt remSh hsh)
        rw [isAncestor_prefix ht.dagWf hp hxLt] at htx ⊢; exact h5 x hx htx
      · intro mc0 hpmc htmc
        by_cases hcm : cr = m
        · subst hcm; rw [updMachine_same, hpm'] at hpmc; injection hpmc with heq; subst heq
          have hrMain : isAncestor d' r (s.machines cr).main = true := by
            rw [isAncestor_prefix ht.dagWf hp (ht.mainLt cr)]; exact h1
          exact isAncestor_step hwf' (by rw [hmcPars]; simp) hrMain
        · rw [updMachine_other hcm] at hpmc
          have hmcLt := ht.pendingMergeLt cr mc0 hpmc
          rw [isAncestor_prefix ht.dagWf hp hmcLt] at htmc ⊢; exact h6 mc0 hpmc htmc
  }

/-- Every target collected by `rollbackLostRace` above `mb := mergeBase s.dag sh m.main` is a
local-only unshared landing created by `m`, so `rollbackLostRace` preserves `TrunkInv`. -/
theorem trunkInv_rollbackLostRace {s : State} (ht : TrunkInv s) {m : MachineId}
    {sh : CommitId} (hls : (s.machines m).sync.lastShared = some sh)
    (hdiv : isAncestor s.dag sh (s.machines m).main = false)
    (cfiles : List FileId) :
    TrunkInv (rollbackLostRace {} s m sh (mergeBase s.dag sh (s.machines m).main) cfiles) := by
  let mb := mergeBase s.dag sh (s.machines m).main
  have hmbProp := singleParent_mergeBase ht.dagWf (s.machines m).main
    (ht.zeroAnc sh (ht.lastSharedLt m sh hls))
    (ht.zeroAnc (s.machines m).main (ht.mainLt m))
    (fun c hc1 hc2 => ht.mainAboveLastSharedSingleParent m sh c hls hc1 hc2)
  have hfb := rollbackLostRace_fullBasicInv ht.toFullBasicInv m sh mb cfiles
  unfold rollbackLostRace at hfb ⊢
  let locals := localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions
  let hitting := locals.filter fun c => listsIntersect (commitChangedFiles s.dag c) cfiles
  let candTarget : CommitId :=
    if (s.machines m).sync.rolledBackOnce then mb
    else match hitting.head? with
      | some earliest => match firstParent s.dag earliest with | some lp => lp | none => mb
      | none => mb
  have hmbAncCand : isAncestor s.dag mb candTarget = true := by
    dsimp only [candTarget]
    split
    · exact isAncestor_refl s.dag mb
    · cases hh : hitting.head? with
      | none => exact isAncestor_refl s.dag mb
      | some earliest =>
        dsimp only
        have heMem : earliest ∈ locals := by
          have h1 := List.mem_of_head? hh; rw [List.mem_filter] at h1; exact h1.1
        have heMain : isAncestor s.dag earliest (s.machines m).main = true :=
          (mem_reachSet ht.dagWf).mp (List.mem_filter.mp heMem).1
        have heNotSh : isAncestor s.dag earliest sh = false := by
          have h2 := (List.mem_filter.mp heMem).2
          rw [Bool.and_eq_true, Bool.and_eq_true] at h2
          cases h0 : isAncestor s.dag earliest sh; rfl; rw [h0] at h2; simp at h2
        have heNotMb : isAncestor s.dag earliest mb = false := by
          cases h0 : isAncestor s.dag earliest mb
          · rfl
          · rw [(hmbProp.2.2.2.1 earliest heMain).mpr h0] at heNotSh; cases heNotSh
        have ⟨_, hmbEar, hlen⟩ := hmbProp.2.2.2.2 earliest heMain heNotMb
        cases hps : parentsOf s.dag earliest with
        | nil => rw [hps] at hlen; cases hlen
        | cons lp rest =>
          cases rest with
          | cons _ _ => rw [hps] at hlen; cases hlen
          | nil =>
            have hfp : firstParent s.dag earliest = some lp := by unfold firstParent; rw [hps]; rfl
            rw [hfp]; dsimp only
            rcases isAncestor_cases ht.dagWf hmbEar with hEq | ⟨q, hq, hmbq⟩
            · subst hEq; rw [isAncestor_refl s.dag mb] at heNotMb; cases heNotMb
            · rw [hps, List.mem_singleton] at hq; subst hq; exact hmbq
  let fpChain := firstParentChain s.dag (s.machines m).main
  let targetOpt : Option CommitId :=
    if candTarget != (s.machines m).main && fpChain.contains candTarget then some candTarget
    else if mb != (s.machines m).main && fpChain.contains mb then some mb
    else none
  have hmbAncTarget : ∀ target, targetOpt = some target → isAncestor s.dag mb target = true := by
    intro target htOpt; dsimp only [targetOpt] at htOpt
    split at htOpt
    · injection htOpt with heq; subst heq; exact hmbAncCand
    · split at htOpt
      · injection htOpt with heq; subst heq; exact isAncestor_refl s.dag mb
      · cases htOpt
  dsimp only at hfb ⊢
  have hgen : ∀ (targetOpt' : Option CommitId),
      (∀ target, targetOpt' = some target → isAncestor s.dag mb target = true) →
      FullBasicInv {} (match targetOpt' with
        | none => { s with machines := updMachine s.machines m { s.machines m with sync := { (s.machines m).sync with mainConflict := true, pendingMerge := none, preLandBlocked := false } } }
        | some target =>
          if hasHumanCommitInSegment s.dag target (s.machines m).main then
            { s with machines := updMachine s.machines m { s.machines m with sync := { (s.machines m).sync with mainConflict := true, pendingMerge := none, preLandBlocked := false } } }
          else match kernelRollback {} s m target (some m) with
            | .ok s' => { s' with machines := updMachine s'.machines m { s'.machines m with sync := { (s'.machines m).sync with pendingMerge := none, mainConflict := false, preLandBlocked := false, rolledBackOnce := true } } }
            | .preLandBlocked => { s with machines := updMachine s.machines m { s.machines m with sync := { (s.machines m).sync with preLandBlocked := true, pendingMerge := none, mainConflict := false } } }
            | .noop => { s with machines := updMachine s.machines m { s.machines m with sync := { (s.machines m).sync with mainConflict := true, pendingMerge := none, preLandBlocked := false } } }) →
      TrunkInv (match targetOpt' with
        | none => { s with machines := updMachine s.machines m { s.machines m with sync := { (s.machines m).sync with mainConflict := true, pendingMerge := none, preLandBlocked := false } } }
        | some target =>
          if hasHumanCommitInSegment s.dag target (s.machines m).main then
            { s with machines := updMachine s.machines m { s.machines m with sync := { (s.machines m).sync with mainConflict := true, pendingMerge := none, preLandBlocked := false } } }
          else match kernelRollback {} s m target (some m) with
            | .ok s' => { s' with machines := updMachine s'.machines m { s'.machines m with sync := { (s'.machines m).sync with pendingMerge := none, mainConflict := false, preLandBlocked := false, rolledBackOnce := true } } }
            | .preLandBlocked => { s with machines := updMachine s.machines m { s.machines m with sync := { (s.machines m).sync with preLandBlocked := true, pendingMerge := none, mainConflict := false } } }
            | .noop => { s with machines := updMachine s.machines m { s.machines m with sync := { (s.machines m).sync with mainConflict := true, pendingMerge := none, preLandBlocked := false } } }) := by
    intro targetOpt' hmbAncT hfb'
    cases targetOpt' with
    | none => exact trunkInv_clear_pending ht hfb' rfl rfl rfl (fun _ h => h)
    | some target =>
      dsimp only at hfb' ⊢
      cases hhum : hasHumanCommitInSegment s.dag target (s.machines m).main with
      | true =>
        simp only [hhum, ↓reduceIte] at hfb' ⊢
        exact trunkInv_clear_pending ht hfb' rfl rfl rfl (fun _ h => h)
      | false =>
        simp only [hhum, Bool.false_eq_true, ↓reduceIte] at hfb' ⊢
        cases hrb : kernelRollback {} s m target (some m) with
        | preLandBlocked =>
          rw [hrb] at hfb'; dsimp only at hfb' ⊢
          exact trunkInv_clear_pending ht hfb' rfl rfl rfl (fun _ h => h)
        | noop =>
          rw [hrb] at hfb'; dsimp only at hfb' ⊢
          exact trunkInv_clear_pending ht hfb' rfl rfl rfl (fun _ h => h)
        | ok s' =>
          rw [hrb] at hfb'; dsimp only at hfb' ⊢
          have hmbT := hmbAncT target rfl
          unfold kernelRollback at hrb; dsimp only at hrb
          split at hrb
          · cases hrb
          · split at hrb
            · cases hrb
            · split at hrb
              · cases hrb
              · injection hrb with hs'Eq; subst hs'Eq
                simp only [updMachine_same, updMachine_idem] at hfb' ⊢
                exact trunkInv_add_main_commit ht rfl (fun _ _ _ h => by cases h)
                  (fun _ _ _ h => by cases h)
                  (fun ts cr hmatch => by
                    dsimp only at hmatch; rcases hmatch with ⟨rfl, rfl⟩
                    refine ⟨rfl, rfl, fun t htMem => ?_⟩
                    have hlocMem : t ∈ localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions := by
                      unfold rollbackTargets at htMem; unfold localOnlyLiveLandings
                      rw [List.mem_filter] at htMem ⊢
                      have htMain : isAncestor s.dag t (s.machines m).main = true := (mem_reachSet ht.dagWf).mp htMem.1
                      have hcond := htMem.2; rw [Bool.and_eq_true, Bool.and_eq_true] at hcond
                      have hnotT : isAncestor s.dag t target = false := by
                        cases h0 : isAncestor s.dag t target; rfl; rw [h0] at hcond; simp at hcond
                      have hnotMb : isAncestor s.dag t mb = false := by
                        cases h0 : isAncestor s.dag t mb
                        · rfl
                        · have := isAncestor_trans ht.dagWf h0 hmbT; rw [this] at hnotT; cases hnotT
                      have hnotSh : isAncestor s.dag t sh = false := by
                        cases h0 : isAncestor s.dag t sh
                        · rfl
                        · rw [(hmbProp.2.2.2.1 t htMain).mp h0] at hnotMb; cases hnotMb
                      exact ⟨htMem.1, by simp only [hnotSh, Bool.not_false, Bool.true_and, hcond.1.2, hcond.2]⟩
                    exact localOnly_unshared_land ht hls hdiv hlocMem)
                  hfb' rfl rfl (Or.inr rfl) (fun _ h => h)
  exact hgen targetOpt hmbAncTarget hfb

theorem trunkInv_doSyncComputeMerge {s : State} (ht : TrunkInv s) (m : MachineId) :
    TrunkInv (doSyncComputeMerge {} s m) := by
  have hfb := doSyncComputeMerge_fullBasicInv ht.toFullBasicInv m
  unfold doSyncComputeMerge at hfb ⊢; dsimp only at hfb ⊢
  cases hfg : ((s.machines m).forgotten || (s.machines m).dupMachine) with
  | true => simp only [↓reduceIte]; exact ht
  | false =>
    simp only [hfg, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
    cases hls : (s.machines m).sync.lastShared with
    | none =>
      simp only [hls] at hfb ⊢
      exact trunkInv_set_pending_main ht hfb rfl hls.symm rfl (fun _ h => h)
    | some sh =>
      simp only [hls] at hfb ⊢
      cases heq : ((s.machines m).main == sh) with
      | true =>
        simp only [heq, ↓reduceIte] at hfb ⊢
        exact trunkInv_clear_pending ht hfb rfl hls.symm rfl (fun _ h => h)
      | false =>
        simp only [heq, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
        cases ha1 : isAncestor s.dag sh (s.machines m).main with
        | true =>
          simp only [ha1, ↓reduceIte] at hfb ⊢
          exact trunkInv_set_pending_main ht hfb rfl hls.symm rfl (fun _ h => h)
        | false =>
          simp only [ha1, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
          cases ha2 : isAncestor s.dag (s.machines m).main sh with
          | true =>
            simp only [ha2, ↓reduceIte, Bool.false_and, Bool.false_eq_true] at hfb ⊢
            exact trunkInv_clear_pending ht hfb rfl hls.symm rfl (fun _ h => h)
          | false =>
            simp only [ha2, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
            cases hm : merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
                (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
            | ok mergedTree =>
              simp only [hm] at hfb ⊢
              exact trunkInv_set_pending_merge ht hls ha1 hfb rfl rfl rfl (fun _ h => h)
            | conflict cfiles =>
              simp only [hm] at hfb ⊢
              exact trunkInv_rollbackLostRace ht hls ha1 cfiles

end Multi
