import AigitFormal.Multi.TrunkStep

/-!
# Multi-machine protocol: Property 4 part 1 (`定局不动` — sync never reverts committed landings)

Proves:
* `committed_not_in_localOnly`: any landing commit already in `remote.shared` is excluded from
  `localOnlyLiveLandings` on every machine.
* `committed_not_reverted_by_sync`: `doSyncComputeMerge` (using rollback-based `抢输`) never
  creates a commit targeting any landing commit already in `remote.shared`.
* `shared_firstParentChain_extends`: every `Act.isNormal` step extends `remote.shared`'s
  first-parent chain monotonically.
-/

namespace Multi

/-- Any landing commit already in `remote.shared` is excluded from `localOnlyLiveLandings` on
every machine whose `sync.lastShared` is populated. -/
theorem committed_not_in_localOnly {s : State} (hr : Reach {} (fun a => a.isNormal = true) s)
    {m : MachineId} {remSh sh landC : CommitId}
    (hrem : s.remote.shared = some remSh)
    (hls : (s.machines m).sync.lastShared = some sh)
    (hcomm : isAncestor s.dag landC remSh = true) :
    landC ∉ localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions := by
  have ht := reach_trunkInv hr
  intro hmem
  unfold localOnlyLiveLandings at hmem; rw [List.mem_filter] at hmem
  have hmain : isAncestor s.dag landC (s.machines m).main = true := (mem_reachSet ht.dagWf).mp hmem.1
  have hcond := hmem.2; rw [Bool.and_eq_true, Bool.and_eq_true] at hcond
  have hnotSh : isAncestor s.dag landC sh = false := by
    cases h0 : isAncestor s.dag landC sh; rfl; rw [h0] at hcond; simp at hcond
  have hlandKind : ∃ ch ver cr, isLandKind s.dag landC ch ver cr := by
    cases hcl : commitLanding s.dag landC with
    | none => rw [hcl] at hcond; simp at hcond
    | some p =>
      unfold commitLanding at hcl
      cases hget : s.dag[landC]? with
      | none => rw [hget] at hcl; cases hcl
      | some n =>
        rw [hget] at hcl; dsimp only at hcl
        cases hk : n.kind with
        | land ch ver cr => exact ⟨ch, ver, cr, n, hget, hk⟩
        | git mg tag frg =>
          rw [hk] at hcl
          cases frg with
          | none => cases hcl
          | some f => exact absurd hk (ht.noForged landC n hget mg tag f)
        | _ => rw [hk] at hcl; cases hcl
  rcases hlandKind with ⟨ch, ver, cr, hlk⟩
  have hinSh := ht.sharedLandKnown m sh remSh landC ch ver cr hrem hls (Or.inl hmain) hlk hcomm
  rw [hinSh] at hnotSh; cases hnotSh

/-- Executing `doSyncComputeMerge` on any machine never creates a revert or rollback commit
targeting a landing commit `landC` that is already in `remote.shared`. -/
theorem committed_not_reverted_by_sync {s : State} (hr : Reach {} (fun a => a.isNormal = true) s)
    {m : MachineId} {remSh landC : CommitId}
    (hrem : s.remote.shared = some remSh)
    (hcomm : isAncestor s.dag landC remSh = true)
    {c : CommitId}
    (hrev : landC ∈ commitRevertTargets (step {} s (.syncComputeMerge m)).dag c) :
    c < s.dag.length ∧ landC ∈ commitRevertTargets s.dag c := by
  have ht := reach_trunkInv hr
  have ht' := step_trunkInv ht (a := .syncComputeMerge m) rfl
  have hp := step_dagPrefix {} s (.syncComputeMerge m)
  by_cases hlt : c < s.dag.length
  · rw [commitRevertTargets_prefix hp hlt] at hrev; exact ⟨hlt, hrev⟩
  · exfalso
    have hrem' : (step {} s (.syncComputeMerge m)).remote.shared = some remSh := by
      rw [nonPush_remote_shared_eq (fun _ _ h => by cases h) (by intro h; cases h)
            (fun _ h => by cases h) (fun _ _ _ _ h => by cases h), hrem]
    have hnewSync : ∃ ts cr, commitSyncRevertTargets (step {} s (.syncComputeMerge m)).dag c = some (ts, cr) ∧
        landC ∈ ts := by
      have hintern : ∀ (node : CommitNode),
          (∀ t, t ∈ (match node.kind with
            | .revert t (some _) => [t]
            | .rollback _ ts (some _) => ts
            | _ => []) → True) →
          (∀ t, t ∈ (match node.kind with
            | .revert t none => [t]
            | .rollback _ ts none => ts
            | .git _ _ (some (.revert t)) => [t]
            | _ => []) → False) →
          landC ∈ commitRevertTargets (internCommit s.dag node).1 c →
          ∃ ts cr, commitSyncRevertTargets (internCommit s.dag node).1 c = some (ts, cr) ∧ landC ∈ ts := by
        intro node _ hnotHuman hc
        unfold commitRevertTargets internCommit at hc
        cases hf : s.dag.findIdx? (· == node) with
        | some _ =>
          rw [hf] at hc; dsimp only at hc
          cases hg : s.dag[c]? with
          | none => rw [hg] at hc; cases hc
          | some _ => exact absurd (List.getElem?_eq_some_iff.mp hg).1 hlt
        | none =>
          rw [hf] at hc; dsimp only at hc
          rw [List.getElem?_append_right (Nat.le_of_not_lt hlt)] at hc
          cases hd : c - s.dag.length with
          | succ _ => rw [hd] at hc; simp at hc
          | zero =>
            rw [hd] at hc; simp only [List.getElem?_cons_zero] at hc
            have hget : (internCommit s.dag node).1[c]? = some node := by
              unfold internCommit; rw [hf]; dsimp only
              rw [List.getElem?_append_right (Nat.le_of_not_lt hlt), hd]; rfl
            cases hnk : node.kind with
            | revert t sb =>
              rw [hnk] at hc
              cases sb with
              | none => exact False.elim (hnotHuman landC (by rw [hnk]; exact hc))
              | some cr => exact ⟨[t], cr, by unfold commitSyncRevertTargets; rw [hget]; dsimp only; rw [hnk], hc⟩
            | rollback tgt ts sb =>
              rw [hnk] at hc
              cases sb with
              | none => exact False.elim (hnotHuman landC (by rw [hnk]; exact hc))
              | some cr => exact ⟨ts, cr, by unfold commitSyncRevertTargets; rw [hget]; dsimp only; rw [hnk], hc⟩
            | git _ _ frg =>
              rw [hnk] at hc
              cases frg with
              | none => cases hc
              | some f => cases f with
                | land _ _ => cases hc
                | revert t => exact False.elim (hnotHuman landC (by rw [hnk]; exact hc))
            | _ => rw [hnk] at hc; cases hc
      have hsameEmpty : landC ∈ commitRevertTargets s.dag c →
          ∃ ts cr, commitSyncRevertTargets s.dag c = some (ts, cr) ∧ landC ∈ ts := by
        intro hc; unfold commitRevertTargets at hc
        cases hg : s.dag[c]? with
        | none => rw [hg] at hc; cases hc
        | some _ => exact absurd (List.getElem?_eq_some_iff.mp hg).1 hlt
      have hdEq : (step {} s (.syncComputeMerge m)).dag = s.dag ∨
          ∃ node, (step {} s (.syncComputeMerge m)).dag = (internCommit s.dag node).1 ∧
            (∀ t, t ∈ (match node.kind with
              | .revert t none => [t]
              | .rollback _ ts none => ts
              | .git _ _ (some (.revert t)) => [t]
              | _ => []) → False) := by
        unfold step doSyncComputeMerge; dsimp only
        split; · exact Or.inl rfl
        cases (s.machines m).sync.lastShared with
        | none => exact Or.inl rfl
        | some sh =>
          dsimp only
          split; · exact Or.inl rfl
          split; · exact Or.inl rfl
          split
          · exact Or.inl rfl
          · cases merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
                (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
            | ok _ =>
              simp only [Bool.false_eq_true, ↓reduceIte]
              exact Or.inr ⟨_, rfl, fun _ h => by cases h⟩
            | conflict cfiles =>
              simp only [Bool.false_eq_true, ↓reduceIte]
              unfold rollbackLostRace; dsimp only
              split; · exact Or.inl rfl
              split; · exact Or.inl rfl
              rename_i target _ _
              cases hrb : kernelRollback {} s m target (some m) with
              | preLandBlocked => exact Or.inl rfl
              | noop => exact Or.inl rfl
              | ok s' =>
                dsimp only
                unfold kernelRollback at hrb; dsimp only at hrb
                split at hrb; · cases hrb
                split at hrb; · cases hrb
                split at hrb; · cases hrb
                injection hrb with heq; subst heq
                exact Or.inr ⟨_, rfl, fun _ h => by cases h⟩
      rcases hdEq with heq | ⟨node, heq, hnotHuman⟩
      · rw [heq] at hrev ⊢; exact hsameEmpty hrev
      · rw [heq] at hrev ⊢; exact hintern node (fun _ _ => trivial) hnotHuman hrev
    rcases hnewSync with ⟨ts, cr, hsr, hmemTs⟩
    have ⟨_, hall⟩ := ht'.syncRevertInv c ts cr remSh hrem' hsr
    have ⟨_, _, _, hfpImp, _⟩ := hall landC hmemTs
    have hcomm' : isAncestor (step {} s (.syncComputeMerge m)).dag landC remSh = true := by
      rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hrem)]; exact hcomm
    have hcAncRem := hfpImp remSh (firstParentChain_self_mem _ remSh) hcomm'
    have hle := isAncestor_le ht'.dagWf hcAncRem
    exact hlt (Nat.lt_of_le_of_lt hle (ht.sharedLt remSh hrem))

/-- Every `Act.isNormal` step extends `remote.shared`'s first-parent chain monotonically. -/
theorem shared_firstParentChain_extends {s : State} (ht : TrunkInv s) {a : Act}
    (hn : a.isNormal = true) {oldSh : CommitId} (hsh : s.remote.shared = some oldSh) :
    ∃ newSh suffix, (step {} s a).remote.shared = some newSh ∧
      firstParentChain (step {} s a).dag newSh = firstParentChain s.dag oldSh ++ suffix := by
  have hp := step_dagPrefix {} s a
  have hshLt := ht.sharedLt oldSh hsh
  cases ha : a with
  | resetRemote => rw [ha] at hn; simp [Act.isNormal] at hn
  | forcePushRemote _ => rw [ha] at hn; simp [Act.isNormal] at hn
  | dupSitePush _ _ _ _ => rw [ha] at hn; simp [Act.isNormal] at hn
  | remoteDirectCommit p tag edits frg =>
    cases frg with
    | some _ => rw [ha] at hn; simp [Act.isNormal] at hn
    | none =>
      have hfb := doRemoteDirectCommit_fullBasicInv ht.toFullBasicInv p tag edits none
      unfold step doRemoteDirectCommit at hfb ⊢; dsimp only at hfb ⊢
      cases hcond : remoteDirectOk s p none with
      | false => simp only [Bool.false_eq_true, ↓reduceIte]; exact ⟨oldSh, [], hsh, by simp⟩
      | true =>
        simp only [hcond, ↓reduceIte] at hfb ⊢
        unfold remoteDirectOk at hcond; dsimp only at hcond
        rw [Bool.and_eq_true, Bool.and_eq_true, hsh] at hcond
        have hpEq : p = oldSh := beq_iff_eq.mp hcond.1.2
        subst hpEq
        let node : CommitNode := { parents := [p], kind := .git 999 tag none, tree := applyEdits (treeOf s.dag p) edits }
        have hfp : firstParent (internCommit s.dag node).1 (internCommit s.dag node).2 = some p := by
          unfold firstParent parentsOf; rw [internCommit_node s.dag node]; rfl
        refine ⟨(internCommit s.dag node).2, [(internCommit s.dag node).2], rfl, ?_⟩
        rw [firstParentChain_step hfb.dagWf hfp,
            firstParentChain_prefix ht.dagWf (internCommit_prefix s.dag node) hshLt]
  | syncPush m la =>
    unfold step doSyncPush; dsimp only
    split
    · exact ⟨oldSh, [], hsh, by simp⟩
    · split
      · exact ⟨oldSh, [], hsh, by simp⟩
      · have hptShape : ∀ t, pushTargetOf s m = some t →
            t = (s.machines m).main ∨ (s.machines m).sync.pendingMerge = some t := by
          intro t ht0; unfold pushTargetOf at ht0; dsimp only at ht0
          cases hpm : (s.machines m).sync.pendingMerge with
          | some mc => rw [hpm] at ht0; injection ht0 with heq; subst heq; exact Or.inr rfl
          | none =>
            rw [hpm] at ht0
            cases hls : (s.machines m).sync.lastShared with
            | none => rw [hls] at ht0; injection ht0 with heq; subst heq; exact Or.inl rfl
            | some sh0 =>
              rw [hls] at ht0; dsimp only at ht0
              split at ht0; · injection ht0 with heq; subst heq; exact Or.inl rfl
              · cases ht0
        have hcore : ∃ newSh suffix, (match pushTargetOf s m with
            | none => (s.remote.shared, (s.machines m).sync.lastShared)
            | some t => if (match s.remote.shared with | none => true | some cur => isAncestor s.dag cur t) then
                          (some t, if la then none else some t)
                        else (s.remote.shared, (s.machines m).sync.lastShared)).1 = some newSh ∧
            firstParentChain s.dag newSh = firstParentChain s.dag oldSh ++ suffix := by
          cases hpt : pushTargetOf s m with
          | none => exact ⟨oldSh, [], hsh, by simp⟩
          | some t =>
            dsimp only; rw [hsh]; dsimp only
            by_cases hanc : isAncestor s.dag oldSh t = true
            · simp only [hanc, ↓reduceIte]
              have ⟨_, suf, hch, _⟩ := pushTarget_firstParentChain ht hsh (hptShape t hpt) hanc
              exact ⟨t, suf, rfl, hch⟩
            · simp only [hanc, Bool.false_eq_true, ↓reduceIte]
              exact ⟨oldSh, [], rfl, by simp⟩
        split <;> exact hcore
  | _ =>
    rw [← ha]
    have hrem := nonPush_remote_shared_eq (cfg := {}) (s := s) (a := a)
      (fun _ _ h => by rw [h] at ha; cases ha) (fun h => by rw [h] at ha; cases ha)
      (fun _ h => by rw [h] at ha; cases ha) (fun _ _ _ _ h => by rw [h] at ha; cases ha)
    refine ⟨oldSh, [], by rw [hrem, hsh], ?_⟩
    rw [firstParentChain_prefix ht.dagWf hp hshLt]; simp

end Multi
