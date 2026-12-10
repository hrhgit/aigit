import AigitFormal.Multi.TrunkStep

/-!
# Multi-machine protocol: Property 4 part 1 (`定局不动` — sync never reverts committed landings)

Proves:
* `committed_not_in_localOnly`: any landing commit already in `remote.shared` is excluded from
  `localOnlyLiveLandings` on every machine.
* `committed_not_reverted_by_sync`: `doSyncComputeMerge` never creates a revert commit targeting
  any landing commit already in `remote.shared`.
* `shared_firstParentChain_extends`: every `Act.isNormal` step extends `remote.shared`'s
  first-parent chain monotonically (used by `CommittedLive.lean` for part 2 of Property 4).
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
  unfold localOnlyLiveLandings at hmem
  rw [List.mem_filter] at hmem
  have hmain : isAncestor s.dag landC (s.machines m).main = true := (mem_reachSet ht.dagWf).mp hmem.1
  have hcond := hmem.2
  rw [Bool.and_eq_true, Bool.and_eq_true] at hcond
  have hnotSh : isAncestor s.dag landC sh = false := by
    cases h0 : isAncestor s.dag landC sh
    · rfl
    · rw [h0] at hcond; simp at hcond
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

/-- Executing `doSyncComputeMerge` on any machine never creates a revert commit targeting a
landing commit `landC` that is already in `remote.shared`. -/
theorem committed_not_reverted_by_sync {s : State} (hr : Reach {} (fun a => a.isNormal = true) s)
    {m : MachineId} {remSh landC : CommitId}
    (hrem : s.remote.shared = some remSh)
    (hcomm : isAncestor s.dag landC remSh = true)
    {c : CommitId}
    (hrev : commitRevertTarget (step {} s (.syncComputeMerge m)).dag c = some landC) :
    c < s.dag.length ∧ commitRevertTarget s.dag c = some landC := by
  have hsame : commitRevertTarget s.dag c = some landC →
      c < s.dag.length ∧ commitRevertTarget s.dag c = some landC := fun hc => by
    have hlt : c < s.dag.length := by
      unfold commitRevertTarget at hc
      cases hg : s.dag[c]? with
      | none => rw [hg] at hc; cases hc
      | some _ => exact (List.getElem?_eq_some_iff.mp hg).1
    exact ⟨hlt, hc⟩
  have hrb : ∀ (sh : CommitId) (locals : List CommitId) (fuel target : CommitId),
      (s.machines m).sync.lastShared = some sh →
      (∀ x ∈ locals, x ∈ localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions) →
      target ∈ locals →
      commitRevertTarget (revertWithBlockers {} s m locals fuel target).dag c = some landC →
      c < s.dag.length ∧ commitRevertTarget s.dag c = some landC := by
    intro sh locals fuel
    induction fuel with
    | zero => intro target _ _ _ hc; exact hsame hc
    | succ k ih =>
      intro target hls hloc hmem hc
      unfold revertWithBlockers at hc; dsimp only at hc
      cases hk : kernelRevertLanding {} s m target (some m) with
      | mk s1 opt =>
        rw [hk] at hc
        cases opt with
        | none =>
          dsimp only at hc
          have hne : target ≠ landC := fun heq => by
            subst heq
            exact committed_not_in_localOnly hr hrem hls hcomm (hloc target hmem)
          unfold kernelRevertLanding at hk; dsimp only at hk
          cases hcl : commitLanding s.dag target with
          | none => rw [hcl] at hk; injection hk with heq _; rw [← heq] at hc; exact hsame hc
          | some p =>
            cases hfp : firstParent s.dag target with
            | none => rw [hcl, hfp] at hk; injection hk with heq _; rw [← heq] at hc; exact hsame hc
            | some lp =>
              rw [hcl, hfp] at hk; dsimp only at hk
              split at hk
              · injection hk with heq _; rw [← heq] at hc; exact hsame hc
              · split at hk
                · injection hk with heq _; rw [← heq] at hc; exact hsame hc
                · split at hk
                  · injection hk with heq _; rw [← heq] at hc; exact hsame hc
                  · cases hm : merge3Tree (treeOf s.dag target) (treeOf s.dag lp) (treeOf s.dag (s.machines m).main) with
                    | conflict _ => rw [hm] at hk; cases hk
                    | ok revTree =>
                      rw [hm] at hk; dsimp only at hk
                      injection hk with heq _; rw [← heq] at hc; dsimp only at hc
                      let node : CommitNode := { parents := [(s.machines m).main], kind := .revert target (some m), tree := revTree }
                      by_cases hlt : c < s.dag.length
                      · rw [commitRevertTarget_prefix (internCommit_prefix s.dag node) hlt] at hc
                        exact ⟨hlt, hc⟩
                      · exfalso
                        unfold commitRevertTarget internCommit at hc
                        cases hf : s.dag.findIdx? (· == node) with
                        | some _ =>
                          rw [hf] at hc; dsimp only at hc
                          cases hg : s.dag[c]? with
                          | none => rw [hg] at hc; cases hc
                          | some _ => exact hlt (List.getElem?_eq_some_iff.mp hg).1
                        | none =>
                          rw [hf] at hc; dsimp only at hc
                          rw [List.getElem?_append_right (Nat.le_of_not_lt hlt)] at hc
                          cases hd : c - s.dag.length with
                          | zero =>
                            rw [hd] at hc; simp only [List.getElem?_cons_zero] at hc
                            injection hc with heqT; exact hne heqT
                          | succ _ => rw [hd] at hc; simp at hc
        | some bf =>
          dsimp only at hc
          cases hgl : (locals.filter fun x => decide (target < x) && listsIntersect (commitChangedFiles s.dag x) bf).getLast? with
          | some nextTarget =>
            rw [hgl] at hc
            have hmemN : nextTarget ∈ locals := (List.mem_filter.mp (List.mem_of_getLast? hgl)).1
            exact ih nextTarget hls hloc hmemN hc
          | none =>
            rw [hgl] at hc; exact hsame hc
  unfold step doSyncComputeMerge at hrev; dsimp only at hrev
  split at hrev
  · exact hsame hrev
  · cases hls : (s.machines m).sync.lastShared with
    | none => rw [hls] at hrev; exact hsame hrev
    | some sh =>
      rw [hls] at hrev; dsimp only at hrev
      split at hrev
      · exact hsame hrev
      · split at hrev
        · exact hsame hrev
        · split at hrev
          · simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte] at hrev; exact hsame hrev
          · cases hm : merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
                (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
            | ok mergedTree =>
              rw [hm] at hrev; simp only [Bool.false_eq_true, ↓reduceIte] at hrev
              let node : CommitNode := { parents := [sh, (s.machines m).main], kind := .merge m, tree := mergedTree }
              by_cases hlt : c < s.dag.length
              · rw [commitRevertTarget_prefix (internCommit_prefix s.dag node) hlt] at hrev
                exact ⟨hlt, hrev⟩
              · exfalso
                unfold commitRevertTarget internCommit at hrev
                cases hf : s.dag.findIdx? (· == node) with
                | some _ =>
                  rw [hf] at hrev; dsimp only at hrev
                  cases hg : s.dag[c]? with
                  | none => rw [hg] at hrev; cases hrev
                  | some _ => exact hlt (List.getElem?_eq_some_iff.mp hg).1
                | none =>
                  rw [hf] at hrev; dsimp only at hrev
                  rw [List.getElem?_append_right (Nat.le_of_not_lt hlt)] at hrev
                  cases hd : c - s.dag.length with
                  | zero => rw [hd] at hrev; simp at hrev
                  | succ _ => rw [hd] at hrev; simp at hrev
            | conflict cfiles =>
              rw [hm] at hrev; dsimp only at hrev
              let locals := localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions
              cases hhit : (locals.filter fun x => listsIntersect (commitChangedFiles s.dag x) cfiles).getLast? with
              | none => dsimp only [locals] at hhit; rw [hhit] at hrev; exact hsame hrev
              | some latestHit =>
                dsimp only [locals] at hhit; rw [hhit] at hrev
                have hmem : latestHit ∈ locals := (List.mem_filter.mp (List.mem_of_getLast? hhit)).1
                exact hrb sh locals (locals.length + 1) latestHit hls (fun _ h => h) hmem hrev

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
  | remoteDirectCommit p tag edits frg =>
    cases frg with
    | some _ => rw [ha] at hn; simp [Act.isNormal] at hn
    | none =>
      have hfb := doRemoteDirectCommit_fullBasicInv ht.toFullBasicInv p tag edits none
      unfold step doRemoteDirectCommit at hfb ⊢; dsimp only at hfb ⊢
      cases hcond : remoteDirectOk s p none with
      | false =>
        simp only [Bool.false_eq_true, ↓reduceIte]
        exact ⟨oldSh, [], hsh, by simp⟩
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
      · let pt? : Option CommitId :=
          match (s.machines m).sync.pendingMerge with
          | some mc => some mc
          | none => match (s.machines m).sync.lastShared with
            | none => some (s.machines m).main
            | some sh0 => if isAncestor s.dag sh0 (s.machines m).main && (s.machines m).main != sh0
                          then some (s.machines m).main else none
        have hptShape : ∀ t, pt? = some t → t = (s.machines m).main ∨ (s.machines m).sync.pendingMerge = some t := by
          intro t ht0; dsimp only [pt?] at ht0
          cases hpm : (s.machines m).sync.pendingMerge with
          | some mc => rw [hpm] at ht0; injection ht0 with heq; subst heq; exact Or.inr rfl
          | none =>
            rw [hpm] at ht0
            cases hls : (s.machines m).sync.lastShared with
            | none => rw [hls] at ht0; injection ht0 with heq; subst heq; exact Or.inl rfl
            | some sh0 =>
              rw [hls] at ht0; dsimp only at ht0
              split at ht0
              · injection ht0 with heq; subst heq; exact Or.inl rfl
              · cases ht0
        change ∃ newSh suffix, (match pt? with
          | none => (s.remote.shared, (s.machines m).sync.lastShared)
          | some t => if (match s.remote.shared with | none => true | some cur => isAncestor s.dag cur t) then
                        (some t, if la then none else some t)
                      else (s.remote.shared, (s.machines m).sync.lastShared)).1 = some newSh ∧
          firstParentChain s.dag newSh = firstParentChain s.dag oldSh ++ suffix
        cases hpt : pt? with
        | none => exact ⟨oldSh, [], hsh, by simp⟩
        | some t =>
          dsimp only; rw [hsh]; dsimp only
          by_cases hanc : isAncestor s.dag oldSh t = true
          · simp only [hanc, ↓reduceIte]
            have ⟨_, suf, hch, _⟩ := pushTarget_firstParentChain ht hsh (hptShape t hpt) hanc
            exact ⟨t, suf, rfl, hch⟩
          · simp only [hanc, Bool.false_eq_true, ↓reduceIte]
            exact ⟨oldSh, [], rfl, by simp⟩
  | _ =>
    rw [← ha]
    have hrem := nonPush_remote_shared_eq (cfg := {}) (s := s) (a := a)
      (fun _ _ h => by rw [h] at ha; cases ha) (fun h => by rw [h] at ha; cases ha)
      (fun _ h => by rw [h] at ha; cases ha) (fun _ _ _ _ h => by rw [h] at ha; cases ha)
    refine ⟨oldSh, [], by rw [hrem, hsh], ?_⟩
    rw [firstParentChain_prefix ht.dagWf hp hshLt]; simp

end Multi
