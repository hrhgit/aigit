import AigitFormal.Multi.TrunkInv

/-!
# Multi-machine protocol: `TrunkInv` preservation for local commits and `syncComputeMerge`

Proves `trunkInv_add_main_commit` and preservation of `TrunkInv` under `kernelLandVersion`,
`kernelRevertLanding`, `doLocalGitCommit`, `revertWithBlockers`, and `doSyncComputeMerge`.
-/

namespace Multi

/-- Appending a single-parent commit (`parents = [m.main]`) on machine `m`'s trunk preserves
`TrunkInv` (covers `localLand`, `localRevert`, `localGitCommit`, `revertWithBlockers`). -/
theorem trunkInv_add_main_commit {s : State} (ht : TrunkInv s) {m : MachineId}
    {node : CommitNode} {ms' : MachineState}
    (hpars : node.parents = [(s.machines m).main])
    (hnf : ∀ x tag f, node.kind ≠ .git x tag (some f))
    (hlandOwn : ∀ ch ver cr, node.kind = .land ch ver cr → cr = m)
    (hsyncRev : ∀ t cr, node.kind = .revert t (some cr) →
      cr = m ∧ isAncestor s.dag t (s.machines m).main = true ∧
      (∃ ch ver, isLandKind s.dag t ch ver m) ∧
      (∀ remSh, s.remote.shared = some remSh →
        isAncestor s.dag t remSh = false ∧
        ∃ sh0, isAncestor s.dag sh0 remSh = true ∧ isAncestor s.dag sh0 t = false) ∧
      ms'.sync.pendingMerge = none)
    (hfb' : FullBasicInv {} { s with dag := (internCommit s.dag node).1, machines := updMachine s.machines m ms' })
    (hmain : ms'.main = (internCommit s.dag node).2)
    (hls : ms'.sync.lastShared = (s.machines m).sync.lastShared)
    (hpm : ms'.sync.pendingMerge = (s.machines m).sync.pendingMerge ∨ ms'.sync.pendingMerge = none) :
    TrunkInv { s with dag := (internCommit s.dag node).1, machines := updMachine s.machines m ms' } := by
  let d' := (internCommit s.dag node).1
  let cid := (internCommit s.dag node).2
  have hp : DagPrefix s.dag d' := internCommit_prefix s.dag node
  have hwf' : DagWf d' := hfb'.dagWf
  have hcidNode : d'[cid]? = some node := internCommit_node s.dag node
  have hcidPars : parentsOf d' cid = [(s.machines m).main] := by
    unfold parentsOf; rw [hcidNode]; exact hpars
  have hmainAncCid : isAncestor d' (s.machines m).main cid = true :=
    isAncestor_parent hwf' (by rw [hcidPars]; exact List.Mem.head _)
  have hnewNode : ∀ c n, d'[c]? = some n → (c < s.dag.length ∧ s.dag[c]? = some n) ∨ (c = cid ∧ n = node) := by
    intro c n hc
    by_cases hlt : c < s.dag.length
    · rw [hp.2 c hlt] at hc; exact Or.inl ⟨hlt, hc⟩
    · dsimp only [d'] at hc
      unfold internCommit at hc
      cases hf : s.dag.findIdx? (· == node) with
      | some idx =>
        rw [hf] at hc; dsimp only at hc
        exact absurd (List.getElem?_eq_some_iff.mp hc).1 hlt
      | none =>
        rw [hf] at hc; dsimp only at hc
        have hcidEq : cid = s.dag.length := by dsimp only [cid]; unfold internCommit; rw [hf]
        rw [List.getElem?_append_right (Nat.le_of_not_lt hlt)] at hc
        cases hd : c - s.dag.length with
        | zero =>
          rw [hd] at hc; simp at hc
          have hceq : c = s.dag.length := Nat.le_antisymm (Nat.le_of_sub_eq_zero hd) (Nat.le_of_not_lt hlt)
          exact Or.inr ⟨hceq.trans hcidEq.symm, hc.symm⟩
        | succ _ => rw [hd] at hc; simp at hc
  have hfreshLand : ∀ ch ver cr, node.kind = .land ch ver cr → cid = s.dag.length := by
    intro ch ver cr hk
    have hcm := hlandOwn ch ver cr hk; subst hcm
    dsimp only [cid]; unfold internCommit
    cases hf : s.dag.findIdx? (· == node) with
    | none => rfl
    | some idx =>
      exfalso
      have hspec := (List.findIdx?_eq_some_iff_getElem.mp hf)
      have hget : s.dag[idx]? = some node := by
        rw [List.getElem?_eq_getElem hspec.1]
        exact congrArg some (beq_iff_eq.mp hspec.2.1)
      have hplt : (s.machines cr).main < idx :=
        ht.dagWf.parentsLt idx node hget _ (by rw [hpars]; exact List.Mem.head _)
      have hle : idx ≤ (s.machines cr).main :=
        isAncestor_le ht.dagWf (ht.landCreatorMain idx ch ver cr ⟨node, hget, hk⟩)
      exact Nat.not_lt_of_ge hle hplt
  have hancCid : ∀ c, isAncestor d' c cid = true → c = cid ∨ isAncestor s.dag c (s.machines m).main = true := by
    intro c hc
    rcases isAncestor_cases hwf' hc with rfl | ⟨p, hp0, hcp⟩
    · exact Or.inl rfl
    · rw [hcidPars, List.mem_singleton] at hp0; subst hp0
      rw [isAncestor_prefix ht.dagWf hp (ht.mainLt m)] at hcp
      exact Or.inr hcp
  have hlr' : ∀ x c, isLocalReach { s with dag := d', machines := updMachine s.machines m ms' } x c →
      (x = m ∧ c = cid) ∨ isLocalReach s x c := by
    intro x c h
    unfold isLocalReach at h; dsimp only at h
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same] at h
      rcases h with h1 | ⟨mc, hpmc, h2⟩
      · rw [hmain] at h1
        rcases hancCid c h1 with rfl | h1'
        · exact Or.inl ⟨rfl, rfl⟩
        · exact Or.inr (Or.inl h1')
      · rcases hpm with hpmEq | hpmNone
        · rw [hpmEq] at hpmc
          rw [isAncestor_prefix ht.dagWf hp (ht.pendingMergeLt x mc hpmc)] at h2
          exact Or.inr (Or.inr ⟨mc, hpmc, h2⟩)
        · rw [hpmNone] at hpmc; cases hpmc
    · rw [updMachine_other hxm] at h
      rcases h with h1 | ⟨mc, hpmc, h2⟩
      · rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)] at h1; exact Or.inr (Or.inl h1)
      · rw [isAncestor_prefix ht.dagWf hp (ht.pendingMergeLt x mc hpmc)] at h2; exact Or.inr (Or.inr ⟨mc, hpmc, h2⟩)
  have hmainMon : ∀ x a, isAncestor s.dag a (s.machines x).main = true →
      isAncestor d' a (updMachine s.machines m ms' x).main = true := by
    intro x a ha
    have ha' : isAncestor d' a (s.machines x).main = true := by
      rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)]; exact ha
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same, hmain]; exact isAncestor_trans hwf' ha' hmainAncCid
    · rw [updMachine_other hxm]; exact ha'
  refine {
    toFullBasicInv := hfb'
    sharedSome := ht.sharedSome
    noForged := fun c n hn x tag f => by
      rcases hnewNode c n hn with ⟨_, hold⟩ | ⟨_, rfl⟩
      · exact ht.noForged c n hold x tag f
      · exact hnf x tag f
    lastSharedAnc := fun x sh remSh hsh hx => by
      dsimp only at hx
      have hx' : (s.machines x).sync.lastShared = some sh := by
        by_cases hxm : x = m
        · subst hxm; rw [updMachine_same, hls] at hx; exact hx
        · rw [updMachine_other hxm] at hx; exact hx
      rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)]
      exact ht.lastSharedAnc x sh remSh hsh hx'
    landCreatorMain := fun c ch ver cr ⟨n, hn, hk⟩ => by
      dsimp only
      rcases hnewNode c n hn with ⟨_, hold⟩ | ⟨rfl, rfl⟩
      · exact hmainMon cr c (ht.landCreatorMain c ch ver cr ⟨n, hold, hk⟩)
      · have hcm := hlandOwn ch ver cr hk; subst hcm
        rw [updMachine_same, hmain]; exact isAncestor_refl d' cid
    unsharedLandOwner := fun x c ch ver cr remSh hsh hlrx ⟨n, hn, hk⟩ hnot => by
      rcases hnewNode c n hn with ⟨hlt, hold⟩ | ⟨rfl, rfl⟩
      · rcases hlr' x c hlrx with ⟨rfl, rfl⟩ | hlrOld
        · have hcidEq : cid = s.dag.length := hfreshLand ch ver cr (by
            have h1 := hcidNode; rw [hn] at h1; injection h1 with h2; rw [← h2]; exact hk)
          exact absurd (hcidEq ▸ hlt) (Nat.lt_irrefl _)
        · rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hnot
          exact ht.unsharedLandOwner x c ch ver cr remSh hsh hlrOld ⟨n, hold, hk⟩ hnot
      · rcases hlr' x cid hlrx with ⟨rfl, _⟩ | hlrOld
        · exact hlandOwn ch ver cr hk
        · have hcidLt := isLocalReach_lt ht.toBasicInv hlrOld
          have hcidEq := hfreshLand ch ver cr hk
          exact absurd (hcidEq ▸ hcidLt) (Nat.lt_irrefl _)
    sharedLandKnown := fun x sh remSh c ch ver cr hsh hx hlrx ⟨n, hn, hk⟩ hanc => by
      dsimp only at hx
      have hx' : (s.machines x).sync.lastShared = some sh := by
        by_cases hxm : x = m
        · subst hxm; rw [updMachine_same, hls] at hx; exact hx
        · rw [updMachine_other hxm] at hx; exact hx
      rcases hnewNode c n hn with ⟨hlt, hold⟩ | ⟨rfl, rfl⟩
      · rcases hlr' x c hlrx with ⟨rfl, rfl⟩ | hlrOld
        · have hcidEq : cid = s.dag.length := hfreshLand ch ver cr (by
            have h1 := hcidNode; rw [hn] at h1; injection h1 with h2; rw [← h2]; exact hk)
          exact absurd (hcidEq ▸ hlt) (Nat.lt_irrefl _)
        · rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hanc
          rw [isAncestor_prefix ht.dagWf hp (ht.lastSharedLt x sh hx')]
          exact ht.sharedLandKnown x sh remSh c ch ver cr hsh hx' hlrOld ⟨n, hold, hk⟩ hanc
      · exfalso
        have hcidEq := hfreshLand ch ver cr hk
        have hle := isAncestor_le hwf' hanc
        have hremLt := ht.sharedLt remSh hsh
        rw [hcidEq] at hle
        exact Nat.not_lt_of_ge hle hremLt
    unsharedMainSingleParent := fun x c remSh hsh hc1 hc2 => by
      dsimp only at hc1
      by_cases hxm : x = m
      · subst hxm; rw [updMachine_same, hmain] at hc1
        rcases hancCid c hc1 with rfl | hc1'
        · rw [hcidPars]; rfl
        · rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hc2
          have hcLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hc1') (ht.mainLt x)
          rw [parentsOf_prefix hp hcLt]
          exact ht.unsharedMainSingleParent x c remSh hsh hc1' hc2
      · rw [updMachine_other hxm, isAncestor_prefix ht.dagWf hp (ht.mainLt x)] at hc1
        rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hc2
        have hcLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hc1) (ht.mainLt x)
        rw [parentsOf_prefix hp hcLt]
        exact ht.unsharedMainSingleParent x c remSh hsh hc1 hc2
    pendingMergeShape := fun x mc remSh hsh hpmc => by
      dsimp only at hpmc ⊢
      have hpmcOld : (s.machines x).sync.pendingMerge = some mc := by
        by_cases hxm : x = m
        · subst hxm; rw [updMachine_same] at hpmc
          rcases hpm with h1 | h2
          · rw [h1] at hpmc; exact hpmc
          · rw [h2] at hpmc; cases hpmc
        · rw [updMachine_other hxm] at hpmc; exact hpmc
      have hmcLt := ht.pendingMergeLt x mc hpmcOld
      rcases ht.pendingMergeShape x mc remSh hsh hpmcOld with h1 | ⟨sh, om, hps, h1, h2, h3⟩
      · exact Or.inl (hmainMon x mc h1)
      · right
        have homLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf h2) (ht.mainLt x)
        refine ⟨sh, om, by rw [parentsOf_prefix hp hmcLt]; exact hps,
          by rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)]; exact h1,
          hmainMon x om h2,
          by rw [isAncestor_prefix ht.dagWf hp homLt]; exact h3⟩
    syncRevertInv := fun r t cr remSh hsh hr => by
      unfold commitSyncRevertInfo at hr
      cases hget : d'[r]? with
      | none => rw [hget] at hr; cases hr
      | some n =>
        rw [hget] at hr
        rcases hnewNode r n hget with ⟨hlt, hold⟩ | ⟨rfl, rfl⟩
        · have hrOld : commitSyncRevertInfo s.dag r = some (t, cr) := by
            unfold commitSyncRevertInfo; rw [hold]; exact hr
          have ⟨h1, h2, ⟨ch, ver, h3⟩, ⟨sh0, h4a, h4b⟩, h5, h6⟩ := ht.syncRevertInv r t cr remSh hsh hrOld
          have htLt := isLandKind_lt h3
          dsimp only
          refine ⟨hmainMon cr r h1, ?_, ⟨ch, ver, (isLandKind_prefix hp htLt).mpr h3⟩, ⟨sh0, ?_, ?_⟩, ?_, ?_⟩
          · rw [isAncestor_prefix ht.dagWf hp hlt]; exact h2
          · rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)]; exact h4a
          · rw [isAncestor_prefix ht.dagWf hp htLt]; exact h4b
          · intro x hx htx
            rw [firstParentChain_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hx
            have hxLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf (firstParentChain_mem_isAncestor ht.dagWf hx))
              (ht.sharedLt remSh hsh)
            rw [isAncestor_prefix ht.dagWf hp hxLt] at htx ⊢
            exact h5 x hx htx
          · intro mc hpmc htmc
            have hpmcOld : (s.machines cr).sync.pendingMerge = some mc := by
              by_cases hcm : cr = m
              · subst hcm; rw [updMachine_same] at hpmc
                rcases hpm with ha | hb
                · rw [ha] at hpmc; exact hpmc
                · rw [hb] at hpmc; cases hpmc
              · rw [updMachine_other hcm] at hpmc; exact hpmc
            have hmcLt := ht.pendingMergeLt cr mc hpmcOld
            rw [isAncestor_prefix ht.dagWf hp hmcLt] at htmc ⊢
            exact h6 mc hpmcOld htmc
        · dsimp only at hr
          cases hnk : n.kind with
          | revert t0 sb =>
            rw [hnk] at hr
            cases sb with
            | none => cases hr
            | some cr0 =>
              simp only [Option.some.injEq, Prod.mk.injEq] at hr
              rcases hr with ⟨rfl, rfl⟩
              have ⟨hcm, htMain, ⟨ch, ver, htLand⟩, htUnsh, hpmNone⟩ := hsyncRev t0 cr0 hnk
              subst hcm
              have ⟨htNotRem, sh0, hsh0Rem, hsh0Not⟩ := htUnsh remSh hsh
              have htLt := isLandKind_lt htLand
              dsimp only
              refine ⟨?_, ?_, ⟨ch, ver, (isLandKind_prefix hp htLt).mpr htLand⟩, ⟨sh0, ?_, ?_⟩, ?_, ?_⟩
              · rw [updMachine_same, hmain]; exact isAncestor_refl d' cid
              · have htMain' : isAncestor d' t0 (s.machines cr0).main = true := by
                  rw [isAncestor_prefix ht.dagWf hp (ht.mainLt cr0)]; exact htMain
                exact isAncestor_trans hwf' htMain' hmainAncCid
              · rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)]; exact hsh0Rem
              · rw [isAncestor_prefix ht.dagWf hp htLt]; exact hsh0Not
              · intro x hx htx
                rw [firstParentChain_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hx
                have hxRem := firstParentChain_mem_isAncestor ht.dagWf hx
                have hxLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hxRem) (ht.sharedLt remSh hsh)
                rw [isAncestor_prefix ht.dagWf hp hxLt] at htx
                have htRem := isAncestor_trans ht.dagWf htx hxRem
                rw [htRem] at htNotRem; cases htNotRem
              · intro mc hpmc _
                rw [updMachine_same, hpmNone] at hpmc; cases hpmc
          | _ => rw [hnk] at hr; cases hr
  }

/-- Clearing `sync.pendingMerge := none` (and optionally updating `mainConflict`) on machine `m`
preserves `TrunkInv`. -/
theorem trunkInv_clear_pending {s : State} (ht : TrunkInv s) {m : MachineId} {ms' : MachineState}
    (hfb' : FullBasicInv {} { s with machines := updMachine s.machines m ms' })
    (hmain : ms'.main = (s.machines m).main)
    (hls : ms'.sync.lastShared = (s.machines m).sync.lastShared)
    (hpm : ms'.sync.pendingMerge = none) :
    TrunkInv { s with machines := updMachine s.machines m ms' } := by
  have hlr' : ∀ x c, isLocalReach { s with machines := updMachine s.machines m ms' } x c →
      isLocalReach s x c := fun x c h => by
    unfold isLocalReach at h ⊢; dsimp only at h
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same, hmain, hpm] at h
      rcases h with h1 | ⟨_, h2, _⟩
      · exact Or.inl h1
      · cases h2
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
      · subst hxm; rw [updMachine_same, hpm] at hpmc; cases hpmc
      · rw [updMachine_other hxm] at hpmc ⊢; exact ht.pendingMergeShape x mc remSh hsh hpmc
    syncRevertInv := fun r t cr remSh hsh hr => by
      have ⟨h1, h2, h3, h4, h5, h6⟩ := ht.syncRevertInv r t cr remSh hsh hr
      dsimp only; by_cases hcm : cr = m
      · subst hcm; rw [updMachine_same, hmain, hpm]
        exact ⟨h1, h2, h3, h4, h5, fun _ h => by cases h⟩
      · rw [updMachine_other hcm]; exact ⟨h1, h2, h3, h4, h5, h6⟩
  }

private theorem updMachine_idem (ms : MachineId → MachineState) (m : MachineId)
    (v1 v2 : MachineState) :
    updMachine (updMachine ms m v1) m v2 = updMachine ms m v2 := by
  funext x
  by_cases h : x = m
  · subst h; simp [updMachine]
  · simp [updMachine, h]

/-! ## Local kernel actions and `revertWithBlockers` -/

theorem trunkInv_localLand {s : State} (ht : TrunkInv s) (m : MachineId) (ver : CommitId) :
    TrunkInv (kernelLandVersion {} s m ver) := by
  have hfb := kernelLandVersion_fullBasicInv ht.toFullBasicInv m ver
  unfold kernelLandVersion at hfb ⊢; dsimp only at hfb ⊢
  cases h1 : !(s.machines m).knownVersions.contains ver with
  | true => simp only [↓reduceIte]; exact ht
  | false =>
    simp only [h1, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
    cases hvi : commitVersionInfo s.dag ver with
    | none => exact ht
    | some info =>
      rcases info with ⟨ch, vs, ow, base⟩
      simp only [hvi] at hfb ⊢
      cases hfc : findChange (s.machines m).changes ch with
      | none => exact ht
      | some e =>
        simp only [hfc] at hfb ⊢
        cases h2 : liveVersion false s.dag (s.machines m).main ch ver with
        | true => simp only [↓reduceIte]; exact ht
        | false =>
          simp only [h2, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
          cases h3 : e.closed.isSome with
          | true => simp only [↓reduceIte]; exact ht
          | false =>
            simp only [h3, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
            split
            · exact ht
            · rename_i h4
              simp only [h4] at hfb
              cases h5 : (s.machines m).reqLog.any (fun r => r.ver == ver && r.mainAt == (s.machines m).main &&
                  (r.outcome == .rejectedConflict || r.outcome == .noop)) with
              | true => simp only [↓reduceIte]; exact ht
              | false =>
                simp only [h5, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
                cases hm : merge3Tree (treeOf s.dag base) (treeOf s.dag ver) (treeOf s.dag (s.machines m).main) with
                | conflict _ =>
                  simp only [hm] at hfb ⊢
                  exact trunkInv_upd_meta ht hfb rfl rfl rfl
                | ok mergedTree =>
                  simp only [hm] at hfb ⊢
                  cases h6 : (mergedTree == treeOf s.dag (s.machines m).main) with
                  | true =>
                    simp only [h6, ↓reduceIte] at hfb ⊢
                    exact trunkInv_upd_meta ht hfb rfl rfl rfl
                  | false =>
                    simp only [h6, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
                    exact trunkInv_add_main_commit ht rfl (fun _ _ _ h => by cases h)
                      (fun _ _ _ h => by injection h with _ _ h3; exact h3.symm)
                      (fun _ _ h => by cases h)
                      hfb rfl rfl (Or.inl rfl)

theorem trunkInv_localRevert {s : State} (ht : TrunkInv s) (m : MachineId) (lc : CommitId) :
    TrunkInv (kernelRevertLanding {} s m lc none).1 := by
  have hfb := kernelRevertLanding_fullBasicInv ht.toFullBasicInv m lc none
  unfold kernelRevertLanding at hfb ⊢; dsimp only at hfb ⊢
  cases hcl : commitLanding s.dag lc with
  | none => exact ht
  | some p =>
    cases hfp : firstParent s.dag lc with
    | none => exact ht
    | some lp =>
      simp only [hcl, hfp] at hfb ⊢
      cases h1 : !(s.machines m).knownVersions.contains p.2 with
      | true => simp only [↓reduceIte]; exact ht
      | false =>
        simp only [h1, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
        cases h2 : !isCommitLive s.dag (s.machines m).main lc with
        | true => simp only [↓reduceIte]; exact ht
        | false =>
          simp only [h2, Bool.false_eq_true, ↓reduceIte, Option.isNone_none, Bool.true_and] at hfb ⊢
          cases h3 : !liveVersion false s.dag (s.machines m).main p.1 p.2 with
          | true => simp only [↓reduceIte]; exact ht
          | false =>
            simp only [h3, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
            cases hm : merge3Tree (treeOf s.dag lc) (treeOf s.dag lp) (treeOf s.dag (s.machines m).main) with
            | conflict _ => exact ht
            | ok _ =>
              simp only [hm] at hfb ⊢
              exact trunkInv_add_main_commit ht rfl (fun _ _ _ h => by cases h)
                (fun _ _ _ h => by cases h) (fun _ _ h => by cases h)
                hfb rfl rfl (Or.inl rfl)

theorem trunkInv_localGitCommit {s : State} (ht : TrunkInv s) (m : MachineId) (tag : Nat)
    (edits : List (FileId × Val)) :
    TrunkInv (doLocalGitCommit {} s m tag edits) := by
  have hfb := doLocalGitCommit_fullBasicInv ht.toFullBasicInv m tag edits
  unfold doLocalGitCommit at hfb ⊢; dsimp only at hfb ⊢
  exact trunkInv_add_main_commit ht rfl (fun _ _ _ h => by cases h)
    (fun _ _ _ h => by cases h) (fun _ _ h => by cases h)
    hfb rfl rfl (Or.inl rfl)

theorem localOnly_unshared_land {s : State} (ht : TrunkInv s) {m : MachineId}
    {sh target : CommitId}
    (hls : (s.machines m).sync.lastShared = some sh)
    (hdiv : isAncestor s.dag sh (s.machines m).main = false)
    (hmem : target ∈ localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions) :
    isAncestor s.dag target (s.machines m).main = true ∧
    (∃ ch ver, isLandKind s.dag target ch ver m) ∧
    (∀ remSh, s.remote.shared = some remSh →
      isAncestor s.dag target remSh = false ∧
      ∃ sh0, isAncestor s.dag sh0 remSh = true ∧ isAncestor s.dag sh0 target = false) := by
  unfold localOnlyLiveLandings at hmem
  rw [List.mem_filter] at hmem
  have htMain : isAncestor s.dag target (s.machines m).main = true := (mem_reachSet ht.dagWf).mp hmem.1
  have hcond := hmem.2
  rw [Bool.and_eq_true, Bool.and_eq_true] at hcond
  have hnotSh : isAncestor s.dag target sh = false := by
    cases h0 : isAncestor s.dag target sh
    · rfl
    · rw [h0] at hcond; simp at hcond
  have hlandOpt : ∃ ch ver, commitLanding s.dag target = some (ch, ver) := by
    cases hcl : commitLanding s.dag target with
    | none => rw [hcl] at hcond; simp at hcond
    | some p => exact ⟨p.1, p.2, rfl⟩
  rcases hlandOpt with ⟨ch, ver, hcl⟩
  have hlandKind : ∃ cr, isLandKind s.dag target ch ver cr := by
    unfold commitLanding at hcl
    cases hget : s.dag[target]? with
    | none => rw [hget] at hcl; cases hcl
    | some n =>
      rw [hget] at hcl; dsimp only at hcl
      cases hk : n.kind with
      | land ch' ver' cr =>
        rw [hk] at hcl; injection hcl with heq; injection heq with h1 h2; subst h1; subst h2
        exact ⟨cr, n, hget, hk⟩
      | git mg tag frg =>
        rw [hk] at hcl
        cases frg with
        | none => cases hcl
        | some f => exact absurd hk (ht.noForged target n hget mg tag f)
      | _ => rw [hk] at hcl; cases hcl
  rcases hlandKind with ⟨cr, hlk⟩
  have hunsh : ∀ remSh, s.remote.shared = some remSh → isAncestor s.dag target remSh = false := by
    intro remSh hrem
    cases h0 : isAncestor s.dag target remSh
    · rfl
    · have hsh := ht.sharedLandKnown m sh remSh target ch ver cr hrem hls (Or.inl htMain) hlk h0
      rw [hsh] at hnotSh; cases hnotSh
  rcases ht.sharedSome with ⟨remSh0, hrem0⟩
  have hcrm : cr = m :=
    ht.unsharedLandOwner m target ch ver cr remSh0 hrem0 (Or.inl htMain) hlk (hunsh remSh0 hrem0)
  cases hcrm
  refine ⟨htMain, ⟨ch, ver, hlk⟩, fun remSh hrem => ⟨hunsh remSh hrem, sh, ht.lastSharedAnc m sh remSh hrem hls, ?_⟩⟩
  cases h0 : isAncestor s.dag sh target
  · rfl
  · have := isAncestor_trans ht.dagWf h0 htMain
    rw [this] at hdiv; cases hdiv

theorem trunkInv_revertWithBlockers {s : State} (ht : TrunkInv s) {m : MachineId}
    {sh : CommitId} {locals : List CommitId}
    (hls : (s.machines m).sync.lastShared = some sh)
    (hdiv : isAncestor s.dag sh (s.machines m).main = false)
    (hloc : ∀ c ∈ locals, c ∈ localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions) :
    ∀ fuel target, target ∈ locals → TrunkInv (revertWithBlockers {} s m locals fuel target) := by
  intro fuel
  induction fuel with
  | zero =>
    intro target _
    have hfb := revertWithBlockers_fullBasicInv ht.toFullBasicInv m locals 0 target
    unfold revertWithBlockers at hfb ⊢; dsimp only at hfb ⊢
    exact trunkInv_clear_pending ht hfb rfl rfl rfl
  | succ k ih =>
    intro target hmem
    have hfb := revertWithBlockers_fullBasicInv ht.toFullBasicInv m locals (k + 1) target
    unfold revertWithBlockers at hfb ⊢; dsimp only at hfb ⊢
    cases hk : kernelRevertLanding {} s m target (some m) with
    | mk s1 opt =>
      rw [hk] at hfb
      cases opt with
      | none =>
        dsimp only at hfb ⊢
        have hlocT := localOnly_unshared_land ht hls hdiv (hloc target hmem)
        unfold kernelRevertLanding at hk; dsimp only at hk
        cases hcl : commitLanding s.dag target with
        | none =>
          rw [hcl] at hk; injection hk with heq _; rw [← heq] at hfb ⊢
          exact trunkInv_clear_pending ht hfb rfl rfl rfl
        | some p =>
          cases hfp : firstParent s.dag target with
          | none =>
            rw [hcl, hfp] at hk; injection hk with heq _; rw [← heq] at hfb ⊢
            exact trunkInv_clear_pending ht hfb rfl rfl rfl
          | some lp =>
            rw [hcl, hfp] at hk; dsimp only at hk
            split at hk
            · injection hk with heq _; rw [← heq] at hfb ⊢; exact trunkInv_clear_pending ht hfb rfl rfl rfl
            · split at hk
              · injection hk with heq _; rw [← heq] at hfb ⊢; exact trunkInv_clear_pending ht hfb rfl rfl rfl
              · split at hk
                · injection hk with heq _; rw [← heq] at hfb ⊢; exact trunkInv_clear_pending ht hfb rfl rfl rfl
                · cases hm : merge3Tree (treeOf s.dag target) (treeOf s.dag lp) (treeOf s.dag (s.machines m).main) with
                  | conflict _ => rw [hm] at hk; cases hk
                  | ok revTree =>
                    rw [hm] at hk; dsimp only at hk
                    injection hk with heq _
                    rw [← heq] at hfb ⊢
                    simp only [updMachine_same, updMachine_idem] at hfb ⊢
                    exact trunkInv_add_main_commit ht rfl (fun _ _ _ h => by cases h)
                      (fun _ _ _ h => by cases h)
                      (fun t0 cr0 h => by
                        injection h with h1 h2; injection h2 with h3; subst h1; subst h3
                        exact ⟨rfl, hlocT.1, hlocT.2.1, hlocT.2.2, rfl⟩)
                      hfb rfl rfl (Or.inr rfl)
      | some bf =>
        dsimp only at hfb ⊢
        cases hgl : (locals.filter fun c => decide (target < c) && listsIntersect (commitChangedFiles s.dag c) bf).getLast? with
        | some nextTarget =>
          have hmemNext : nextTarget ∈ locals := by
            have h1 := List.mem_of_getLast? hgl
            rw [List.mem_filter] at h1
            exact h1.1
          exact ih nextTarget hmemNext
        | none =>
          simp only [hgl] at hfb ⊢
          exact trunkInv_clear_pending ht hfb rfl rfl rfl

end Multi
