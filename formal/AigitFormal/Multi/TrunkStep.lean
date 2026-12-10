import AigitFormal.Multi.TrunkPush

namespace Multi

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
        | some idx => rw [hf] at hc; dsimp only at hc; exact absurd (List.getElem?_eq_some_iff.mp hc).1 hlt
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
      unsharedLandOwner := fun x c ch ver cr remSh hrem hlr hl hf => by
        dsimp only at hrem; injection hrem with heq; subst heq
        have ⟨_, hlOld⟩ := hlandOld c ch ver cr hl
        have hfOld : isAncestor s.dag c p = false := by
          cases h0 : isAncestor s.dag c p; · rfl
          · have h1 : isAncestor d' c p = true := by rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt p holdSh)]; exact h0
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
          cases h0 : isAncestor s.dag c p; · rfl
          · have h1 : isAncestor d' c p = true := by rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt p holdSh)]; exact h0
            have := isAncestor_trans hwf' h1 hpAncCid; rw [this] at hc2; cases hc2
        rw [parentsOf_prefix hp hcLt]
        exact ht.unsharedMainSingleParent x c p holdSh hc1 hc2'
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
      syncRevertInv := fun r t cr remSh hrem hr => by
        dsimp only at hrem; injection hrem with heq; subst heq
        have hrOld : r < s.dag.length ∧ commitSyncRevertInfo s.dag r = some (t, cr) := by
          unfold commitSyncRevertInfo at hr
          cases hget : d'[r]? with
          | none => rw [hget] at hr; cases hr
          | some n =>
            rw [hget] at hr
            rcases hnewNode r n hget with ⟨hlt, hold⟩ | ⟨_, rfl⟩
            · exact ⟨hlt, by unfold commitSyncRevertInfo; rw [hold]; exact hr⟩
            · dsimp only at hr; cases hr
        have ⟨h1, h2, ⟨ch, ver, h3⟩, ⟨sh0, h4a, h4b⟩, h5, h6⟩ := ht.syncRevertInv r t cr p holdSh hrOld.2
        have htLt := isLandKind_lt h3
        have htNotCid : t ≠ cid := by
          intro heq; subst heq; rcases h3 with ⟨n, hn, hk⟩
          have hget : d'[cid]? = some n := by rw [hp.2 cid htLt]; exact hn
          rw [hcidNode] at hget; injection hget with h1; subst h1; cases hk
        refine ⟨by rw [isAncestor_prefix ht.dagWf hp (ht.mainLt cr)]; exact h1,
          by rw [isAncestor_prefix ht.dagWf hp hrOld.1]; exact h2,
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
            rw [isAncestor_prefix ht.dagWf hp hxLt] at htx ⊢
            exact h5 x hpre htx
          · have htp := hancCid t htNotCid htx
            have hrp := h5 p (firstParentChain_self_mem s.dag p) htp
            have hrp' : isAncestor d' r p = true := by
              rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt p holdSh)]; exact hrp
            exact isAncestor_trans hwf' hrp' hpAncCid
        · intro mc hpmc htmc
          have hmcLt := ht.pendingMergeLt cr mc hpmc
          rw [isAncestor_prefix ht.dagWf hp hmcLt] at htmc ⊢
          exact h6 mc hpmc htmc
    }

/-- Every `Act.isNormal` step preserves `TrunkInv` under `cfg = {}`. -/
theorem step_trunkInv {s : State} (ht : TrunkInv s) {a : Act} (hn : a.isNormal = true) :
    TrunkInv (step {} s a) := by
  cases a with
  | resetRemote => simp [Act.isNormal] at hn
  | forcePushRemote _ => simp [Act.isNormal] at hn
  | remoteDirectCommit p tag edits frg =>
    cases frg with
    | some _ => simp [Act.isNormal] at hn
    | none => exact trunkInv_doRemoteDirectCommit ht p tag edits
  | localPublish m ch base edits =>
    have hfb := doLocalPublish_fullBasicInv ht.toFullBasicInv m ch base edits
    unfold step doLocalPublish at hfb ⊢; dsimp only at hfb ⊢
    cases hanc : !isAncestor s.dag base (s.machines m).main with
    | true => simp only [↓reduceIte]; exact ht
    | false =>
      simp only [hanc, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      cases hfc : findChange (s.machines m).changes ch with
      | none =>
        simp only [hfc] at hfb ⊢
        exact trunkInv_add_version ht rfl hfb rfl rfl rfl
      | some e =>
        simp only [hfc] at hfb ⊢
        cases hown : (e.owner != m || e.closed.isSome) with
        | true => simp only [↓reduceIte]; exact ht
        | false =>
          simp only [hown, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
          exact trunkInv_add_version ht rfl hfb rfl rfl rfl
  | localClose m ch =>
    have hfb := doLocalClose_fullBasicInv ht.toFullBasicInv m ch
    unfold step doLocalClose at hfb ⊢; dsimp only at hfb ⊢
    cases hfc : findChange (s.machines m).changes ch with
    | none => exact ht
    | some e =>
      simp only [hfc] at hfb ⊢
      cases hc : e.closed.isSome with
      | true => simp only [↓reduceIte]; exact ht
      | false =>
        simp only [hc, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
        exact trunkInv_upd_meta ht hfb rfl rfl rfl
  | localLand m ver => exact trunkInv_localLand ht m ver
  | localRevert m lc => exact trunkInv_localRevert ht m lc
  | localGitCommit m tag edits => exact trunkInv_localGitCommit ht m tag edits
  | syncAsk m =>
    have hfb := step_fullBasicInv ht.toFullBasicInv (.syncAsk m)
    unfold step doSyncAsk at hfb ⊢; dsimp only at hfb ⊢
    cases h1 : (!(s.machines m).online || (s.machines m).forgotten) with
    | true => simp only [↓reduceIte]; exact ht
    | false =>
      simp only [h1, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      cases h2 : (findRemoteSheet s.remote.sheets m == some .forgotten) with
      | true => simp only [h2, ↓reduceIte] at hfb ⊢; exact trunkInv_upd_meta ht hfb rfl rfl rfl
      | false => simp only [Bool.false_eq_true, ↓reduceIte]; exact ht
  | syncPull m =>
    have hfb := step_fullBasicInv ht.toFullBasicInv (.syncPull m)
    unfold step doSyncPull at hfb ⊢; dsimp only at hfb ⊢
    cases h1 : (!(s.machines m).online || (s.machines m).forgotten) with
    | true => simp only [↓reduceIte]; exact ht
    | false =>
      simp only [h1, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      cases h2 : (findRemoteSheet s.remote.sheets m == some .forgotten) with
      | true => simp only [h2, ↓reduceIte] at hfb ⊢; exact trunkInv_upd_meta ht hfb rfl rfl rfl
      | false =>
        simp only [h2, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
        rcases ht.sharedSome with ⟨remSh, hremSh⟩
        cases hchg : ((s.machines m).sync.lastShared != s.remote.shared) with
        | false =>
          have heq : (s.machines m).sync.lastShared = s.remote.shared := by
            cases h0 : (s.machines m).sync.lastShared == s.remote.shared
            · simp [bne, h0] at hchg
            · exact beq_iff_eq.mp h0
          simp only [hchg, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
          exact trunkInv_upd_meta ht hfb rfl heq.symm rfl
        | true =>
          simp only [hchg, ↓reduceIte] at hfb ⊢
          let ms' : MachineState := { s.machines m with
            sync := { lastShared := s.remote.shared
                      pulledSheets := s.remote.sheets.foldl (fun acc (other, rs) =>
                        if other == m then acc else acceptRemoteSheet {} acc other rs)
                        (s.machines m).sync.pulledSheets
                      pendingMerge := none, mainConflict := false } }
          have hlr' : ∀ x c, isLocalReach { s with machines := updMachine s.machines m ms' } x c →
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
            sharedSome := ht.sharedSome
            noForged := ht.noForged
            lastSharedAnc := fun x s0 r0 hr0 hx => by
              dsimp only at hx; by_cases hxm : x = m
              · subst hxm; rw [updMachine_same, hr0] at hx; injection hx with heq; subst heq; exact isAncestor_refl s.dag _
              · rw [updMachine_other hxm] at hx; exact ht.lastSharedAnc x s0 r0 hr0 hx
            landCreatorMain := fun c ch ver cr hl => by
              dsimp only; by_cases hcm : cr = m
              · subst hcm; rw [updMachine_same]; exact ht.landCreatorMain c ch ver cr hl
              · rw [updMachine_other hcm]; exact ht.landCreatorMain c ch ver cr hl
            unsharedLandOwner := fun x c ch ver cr r0 hr0 hlr hl hf =>
              ht.unsharedLandOwner x c ch ver cr r0 hr0 (hlr' x c hlr) hl hf
            sharedLandKnown := fun x s0 r0 c ch ver cr hr0 hx hlr hl hanc => by
              dsimp only at hx; by_cases hxm : x = m
              · subst hxm; rw [updMachine_same, hr0] at hx; injection hx with heq; subst heq; exact hanc
              · rw [updMachine_other hxm] at hx; exact ht.sharedLandKnown x s0 r0 c ch ver cr hr0 hx (hlr' x c hlr) hl hanc
            unsharedMainSingleParent := fun x c r0 hr0 hc1 hc2 => by
              dsimp only at hc1; by_cases hxm : x = m
              · subst hxm; rw [updMachine_same] at hc1; exact ht.unsharedMainSingleParent x c r0 hr0 hc1 hc2
              · rw [updMachine_other hxm] at hc1; exact ht.unsharedMainSingleParent x c r0 hr0 hc1 hc2
            pendingMergeShape := fun x mc r0 hr0 hpmc => by
              dsimp only at hpmc ⊢; by_cases hxm : x = m
              · subst hxm; rw [updMachine_same] at hpmc; cases hpmc
              · rw [updMachine_other hxm] at hpmc ⊢; exact ht.pendingMergeShape x mc r0 hr0 hpmc
            syncRevertInv := fun r t cr r0 hr0 hr => by
              have ⟨hr1, hr2, hr3, hr4, hr5, hr6⟩ := ht.syncRevertInv r t cr r0 hr0 hr
              dsimp only; by_cases hcm : cr = m
              · subst hcm; rw [updMachine_same]; exact ⟨hr1, hr2, hr3, hr4, hr5, fun _ h => by cases h⟩
              · rw [updMachine_other hcm]; exact ⟨hr1, hr2, hr3, hr4, hr5, hr6⟩
          }
  | syncComputeMerge m => exact trunkInv_doSyncComputeMerge ht m
  | syncPush m la => exact trunkInv_doSyncPush ht m la
  | syncAdvanceLocal m => exact trunkInv_doSyncAdvanceLocal ht m
  | syncReceiveVersions m =>
    have hfb := doSyncReceiveVersions_fullBasicInv ht.toFullBasicInv m
    unfold step doSyncReceiveVersions at hfb ⊢; dsimp only at hfb ⊢
    cases hfg : (s.machines m).forgotten with
    | true => simp only [↓reduceIte]; exact ht
    | false =>
      simp only [hfg, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      have hpres : ∀ (ver : CommitId) (fl : Bool) (acc : MachineState),
          (receiveOneVersion {} s.dag m acc ver fl).main = acc.main ∧
          (receiveOneVersion {} s.dag m acc ver fl).sync = acc.sync := fun ver fl acc => by
        unfold receiveOneVersion; dsimp only
        cases commitVersionInfo s.dag ver with
        | none => exact ⟨rfl, rfl⟩
        | some info =>
          dsimp only; split; · exact ⟨rfl, rfl⟩
          cases findChange acc.changes info.1 with
          | none => exact ⟨rfl, rfl⟩
          | some _ =>
            dsimp only; split
            · split <;> exact ⟨rfl, rfl⟩
            · split
              · exact ⟨rfl, rfl⟩
              · split <;> exact ⟨rfl, rfl⟩
      have h1 : ∀ (ps : List (MachineId × RemoteSheet)) (acc : MachineState),
          (ps.foldl (fun acc p => if p.1 == m then acc else match p.2 with
            | .forgotten => acc
            | .active sheet => sheet.entries.foldl (fun acc2 e => match e.2 with
                | .latest ver => if ver < s.dag.length then receiveOneVersion {} s.dag m acc2 ver false else acc2
                | .landing _ => acc2) acc) acc).main = acc.main ∧
          (ps.foldl (fun acc p => if p.1 == m then acc else match p.2 with
            | .forgotten => acc
            | .active sheet => sheet.entries.foldl (fun acc2 e => match e.2 with
                | .latest ver => if ver < s.dag.length then receiveOneVersion {} s.dag m acc2 ver false else acc2
                | .landing _ => acc2) acc) acc).sync = acc.sync := by
        intro ps; induction ps with
        | nil => intro _; exact ⟨rfl, rfl⟩
        | cons p rest ih =>
          intro acc; simp only [List.foldl_cons]
          rw [(ih _).1, (ih _).2]
          split
          · exact ⟨rfl, rfl⟩
          · cases p.2 with
            | forgotten => exact ⟨rfl, rfl⟩
            | active sheet =>
              have hin : ∀ (es : List (ChangeId × SheetEntry)) (a0 : MachineState),
                  (es.foldl (fun acc2 e => match e.2 with
                    | .latest ver => if ver < s.dag.length then receiveOneVersion {} s.dag m acc2 ver false else acc2
                    | .landing _ => acc2) a0).main = a0.main ∧
                  (es.foldl (fun acc2 e => match e.2 with
                    | .latest ver => if ver < s.dag.length then receiveOneVersion {} s.dag m acc2 ver false else acc2
                    | .landing _ => acc2) a0).sync = a0.sync := by
                intro es; induction es with
                | nil => intro _; exact ⟨rfl, rfl⟩
                | cons e erest ih2 =>
                  intro a0; simp only [List.foldl_cons]
                  rw [(ih2 _).1, (ih2 _).2]
                  cases e.2 with
                  | landing _ => exact ⟨rfl, rfl⟩
                  | latest ver =>
                    dsimp only; split
                    · exact hpres ver false a0
                    · exact ⟨rfl, rfl⟩
              exact hin sheet.entries acc
      have h2 : ∀ (vrs : List VersionRef) (acc : MachineState),
          (vrs.foldl (fun acc vr => if vr.owner == m then acc
            else if !(landingCommitsFor s.dag acc.main vr.ver).isEmpty then receiveOneVersion {} s.dag m acc vr.ver true
            else acc) acc).main = acc.main ∧
          (vrs.foldl (fun acc vr => if vr.owner == m then acc
            else if !(landingCommitsFor s.dag acc.main vr.ver).isEmpty then receiveOneVersion {} s.dag m acc vr.ver true
            else acc) acc).sync = acc.sync := by
        intro vrs; induction vrs with
        | nil => intro _; exact ⟨rfl, rfl⟩
        | cons vr rest ih =>
          intro acc; simp only [List.foldl_cons]
          rw [(ih _).1, (ih _).2]
          split
          · exact ⟨rfl, rfl⟩
          · split
            · exact hpres vr.ver true acc
            · exact ⟨rfl, rfl⟩
      have hm1 := (h1 (s.machines m).sync.pulledSheets (s.machines m)).1
      have hs1 := (h1 (s.machines m).sync.pulledSheets (s.machines m)).2
      let mid := (s.machines m).sync.pulledSheets.foldl (fun acc p => if p.1 == m then acc else match p.2 with
        | .forgotten => acc
        | .active sheet => sheet.entries.foldl (fun acc2 e => match e.2 with
            | .latest ver => if ver < s.dag.length then receiveOneVersion {} s.dag m acc2 ver false else acc2
            | .landing _ => acc2) acc) (s.machines m)
      have hm2 := (h2 s.remote.versionRefs mid).1
      have hs2 := (h2 s.remote.versionRefs mid).2
      exact trunkInv_upd_meta ht hfb (hm2.trans hm1)
        (congrArg SyncTmp.lastShared (hs2.trans hs1))
        (congrArg SyncTmp.pendingMerge (hs2.trans hs1))
  | syncCloseRemote m =>
    have hfb := doSyncCloseRemote_fullBasicInv ht.toFullBasicInv m
    unfold step doSyncCloseRemote at hfb ⊢; dsimp only at hfb ⊢
    cases hfg : (s.machines m).forgotten with
    | true => simp only [↓reduceIte]; exact ht
    | false =>
      simp only [hfg, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      exact trunkInv_upd_meta ht hfb rfl rfl rfl
  | syncReenqueueReverted m =>
    unfold step doSyncReenqueueReverted; dsimp only
    simp only [Bool.not_false, Bool.false_eq_true, ↓reduceIte]
    split; · exact ht
    generalize pendingSyncReverts false true s.dag (s.machines m).sync.lastShared (s.machines m).main m = revs
    have hfold : ∀ (rs : List (CommitId × CommitId × CommitId × CommitId)) (acc : State),
        TrunkInv acc →
        TrunkInv (rs.foldl (fun acc (_, targetL, ver, entryC) =>
          let mcur := acc.machines m
          let alreadyLive := match commitLanding acc.dag targetL with
            | some (ch, _) => liveVersion false acc.dag mcur.main ch ver
            | none         => false
          let alreadyAsked := mcur.reqLog.any (fun r => r.ver == ver && isAncestor acc.dag entryC r.mainAt)
          if alreadyLive || alreadyAsked then acc
          else kernelLandVersion {} acc m ver) acc) := by
      intro rs; induction rs with
      | nil => intro _ h; exact h
      | cons r rest ih =>
        intro acc hacc; simp only [List.foldl_cons]; apply ih
        by_cases hcond : ((match commitLanding acc.dag r.2.1 with
          | some (ch, _) => liveVersion false acc.dag (acc.machines m).main ch r.2.2.1
          | none => false) ||
          (acc.machines m).reqLog.any (fun r_1 => r_1.ver == r.2.2.1 && isAncestor acc.dag r.2.2.2 r_1.mainAt)) = true
        · simp only [hcond, ↓reduceIte]; exact hacc
        · simp only [hcond]; exact trunkInv_localLand hacc m r.2.2.1
    exact hfold revs s ht
  | killSync m =>
    have hfb := step_fullBasicInv ht.toFullBasicInv (.killSync m)
    unfold step doKillSync at hfb ⊢; dsimp only at hfb ⊢
    let ms' : MachineState := { s.machines m with sync := SyncTmp.empty }
    have hlr' : ∀ x c, isLocalReach { s with machines := updMachine s.machines m ms' } x c →
        isLocalReach s x c := fun x c h => by
      unfold isLocalReach at h ⊢; dsimp only at h; by_cases hxm : x = m
      · subst hxm; rw [updMachine_same] at h
        rcases h with h1 | ⟨_, h2, _⟩
        · exact Or.inl h1
        · cases h2
      · rw [updMachine_other hxm] at h; exact h
    refine {
      toFullBasicInv := hfb
      sharedSome := ht.sharedSome
      noForged := ht.noForged
      lastSharedAnc := fun x s0 r0 hr0 hx => by
        dsimp only at hx; by_cases hxm : x = m
        · subst hxm; rw [updMachine_same] at hx; cases hx
        · rw [updMachine_other hxm] at hx; exact ht.lastSharedAnc x s0 r0 hr0 hx
      landCreatorMain := fun c ch ver cr hl => by
        dsimp only; by_cases hcm : cr = m
        · subst hcm; rw [updMachine_same]; exact ht.landCreatorMain c ch ver cr hl
        · rw [updMachine_other hcm]; exact ht.landCreatorMain c ch ver cr hl
      unsharedLandOwner := fun x c ch ver cr r0 hr0 hlr hl hf =>
        ht.unsharedLandOwner x c ch ver cr r0 hr0 (hlr' x c hlr) hl hf
      sharedLandKnown := fun x s0 r0 c ch ver cr hr0 hx hlr hl hanc => by
        dsimp only at hx; by_cases hxm : x = m
        · subst hxm; rw [updMachine_same] at hx; cases hx
        · rw [updMachine_other hxm] at hx; exact ht.sharedLandKnown x s0 r0 c ch ver cr hr0 hx (hlr' x c hlr) hl hanc
      unsharedMainSingleParent := fun x c r0 hr0 hc1 hc2 => by
        dsimp only at hc1; by_cases hxm : x = m
        · subst hxm; rw [updMachine_same] at hc1; exact ht.unsharedMainSingleParent x c r0 hr0 hc1 hc2
        · rw [updMachine_other hxm] at hc1; exact ht.unsharedMainSingleParent x c r0 hr0 hc1 hc2
      pendingMergeShape := fun x mc r0 hr0 hpmc => by
        dsimp only at hpmc ⊢; by_cases hxm : x = m
        · subst hxm; rw [updMachine_same] at hpmc; cases hpmc
        · rw [updMachine_other hxm] at hpmc ⊢; exact ht.pendingMergeShape x mc r0 hr0 hpmc
      syncRevertInv := fun r t cr r0 hr0 hr => by
        have ⟨h1, h2, h3, h4, h5, h6⟩ := ht.syncRevertInv r t cr r0 hr0 hr
        dsimp only; by_cases hcm : cr = m
        · subst hcm; rw [updMachine_same]; exact ⟨h1, h2, h3, h4, h5, fun _ h => by cases h⟩
        · rw [updMachine_other hcm]; exact ⟨h1, h2, h3, h4, h5, h6⟩
    }
  | setOnline m on =>
    exact trunkInv_upd_meta ht (step_fullBasicInv ht.toFullBasicInv (.setOnline m on)) rfl rfl rfl
  | forgetMachine target =>
    have hfb := step_fullBasicInv ht.toFullBasicInv (.forgetMachine target)
    exact { ht with toFullBasicInv := hfb }
  | deliverStaleSheet m o sh =>
    have hfb := step_fullBasicInv ht.toFullBasicInv (.deliverStaleSheet m o sh)
    unfold step doDeliverStaleSheet at hfb ⊢; dsimp only at hfb ⊢
    cases h1 : (o == m || (s.machines m).forgotten) with
    | true => simp only [↓reduceIte]; exact ht
    | false =>
      simp only [h1, Bool.false_eq_true, ↓reduceIte] at hfb ⊢
      exact trunkInv_upd_meta ht hfb rfl rfl rfl

/-- Every reachable state under `cfg = {}` and `Act.isNormal` satisfies `TrunkInv`. -/
theorem reach_trunkInv {s : State} (hr : Reach {} (fun a => a.isNormal = true) s) :
    TrunkInv s := by
  induction hr with
  | init => exact initState_trunkInv
  | step a ha _ ih => exact step_trunkInv ih ha

end Multi
